use anyhow::{anyhow, Result};
use std::future::Future;
use std::num::NonZeroU64;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, OwnedMutexGuard};
use wasmtime::component::{types::ComponentItem, Component, HasSelf, Linker, ResourceTable};
#[cfg(test)]
use wasmtime::Engine;
use wasmtime::{AsContextMut, CallHook, Store, StoreContextMut};
use wasmtime_wasi::cli::{AsyncStdinStream, IsTerminal, StdoutStream};
use wasmtime_wasi::p3::bindings::{Command as WasiCliCommand, CommandPre as WasiCliCommandPre};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxView, WasiView};

mod pid0_runtime {
    wasmtime::component::bindgen!({
        world: "pid0",
        path: "../../std/kernel/wit",
        with: {
            "wasi": wasmtime_wasi::p3::bindings,
        },
    });
}

mod routing_key_runtime {
    wasmtime::component::bindgen!({
        world: "key-client",
        path: "../guest/routing-key/wit",
    });
}

use crate::fuel_inspector::SettlementBoundary as FuelBoundary;
use crate::metrics::{FuelLimitsShape, FuelMetricsWriter};
use crate::sched::{INITIAL_FUEL, MAX_FUEL, MIN_FUEL, YIELD_INTERVAL, YIELD_RESERVE};

/// Immutable per-Cell ceilings held by a repeatable Executor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FuelLimits {
    /// Lifetime grant authority for one Cell. Zero permits no guest execution.
    pub lifetime: Option<u64>,
    /// Grant authority per scheduler epoch. A finite ceiling must be positive.
    pub per_epoch: Option<NonZeroU64>,
}

impl FuelLimits {
    /// Restrict each dimension independently. An absent restriction inherits the ceiling.
    #[must_use]
    pub fn intersect(self, requested: Self) -> Self {
        fn intersect<T: Ord>(parent: Option<T>, requested: Option<T>) -> Option<T> {
            match (parent, requested) {
                (Some(parent), Some(requested)) => Some(parent.min(requested)),
                (parent, requested) => parent.or(requested),
            }
        }
        Self {
            lifetime: intersect(self.lifetime, requested.lifetime),
            per_epoch: intersect(self.per_epoch, requested.per_epoch),
        }
    }

    /// Construct a fresh scheduler for omitted or scheduled spawn policy.
    #[must_use]
    pub fn scheduled(self) -> FuelScheduler {
        FuelScheduler::with_limits(INITIAL_FUEL, self.lifetime, self.per_epoch)
    }

    /// Construct a fresh scheduler with the legacy oneshot restrictions and fixed quantum.
    ///
    /// `max_per_epoch` is the cumulative authority available in each epoch and
    /// caps the fixed quantum. `min_per_epoch` sets the floor for the fixed
    /// quantum. The constructor applies both bounds once, before the first grant.
    /// Zero tuning bounds select the system defaults. A zero total budget remains finite.
    #[must_use]
    pub fn oneshot(
        self,
        total_budget: u64,
        max_per_epoch: u64,
        min_per_epoch: u64,
    ) -> FuelScheduler {
        let effective_max = if max_per_epoch > 0 {
            max_per_epoch.min(MAX_FUEL)
        } else {
            MAX_FUEL
        };
        let effective_min = if min_per_epoch > 0 {
            min_per_epoch.min(effective_max)
        } else {
            MIN_FUEL.min(effective_max)
        };
        let epoch_limit = NonZeroU64::new(effective_max).expect("legacy epoch limit is positive");
        let limits = self.intersect(Self {
            lifetime: Some(total_budget),
            per_epoch: Some(epoch_limit),
        });
        FuelScheduler::with_limits(
            INITIAL_FUEL.clamp(effective_min, effective_max),
            limits.lifetime,
            limits.per_epoch,
        )
    }
}

/// Owns a Cell’s live fuel grant, authority ledgers and executor handoff countdown.
/// Each grant is the fixed desired quantum capped by the remaining authority.
pub struct FuelScheduler {
    /// The Store's active installation. Retirement takes ownership before
    /// charging either ledger or waiting for another epoch.
    live_slice: Option<FuelSlice>,
    /// Charge, measured from this installation's start, at which a Store-
    /// retaining handoff is due. Retirement carries its unused distance.
    handoff_at: u64,
    /// Fixed desired quantum. Authority ledgers can reduce the actual grant.
    quantum: u64,
    /// Authority restored at each epoch transition, when limited.
    epoch_limit: Option<u64>,
    /// Remaining lifetime authority. `None` means unlimited.
    total_remaining: Option<u64>,
    /// Remaining authority in this epoch. `None` means unlimited.
    epoch_remaining: Option<u64>,
}

/// Disposition of the last fuel installation when an admitted invocation ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalFuel {
    /// The scheduler already took the installation, or never installed a grant.
    NoLiveGrant,
    /// A synchronized boundary established the full charge for the installation.
    Exact(u64),
    /// Published fuel establishes only this minimum charge.
    LowerBound(u64),
    /// The Store supplied no usable balance for the installation.
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FuelDecision {
    Grant(u64),
    Suspend,
    Exhausted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FuelUpdate {
    consumed: u64,
    decision: FuelDecision,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FuelSlice {
    authority: NonZeroU64,
}

impl FuelSlice {
    fn new(authority: NonZeroU64) -> Self {
        Self { authority }
    }

    fn physical(self) -> u64 {
        // The desired quantum is bounded by MAX_FUEL before granting.
        self.authority.get() + YIELD_RESERVE
    }

    fn initial_interval(self, handoff_at: u64) -> u64 {
        self.authority.get().min(handoff_at)
    }

    fn consumed(self, current_fuel: u64) -> u64 {
        self.physical().saturating_sub(current_fuel)
    }
}

/// One epoch opening after settlement of the previous installation.
///
/// This type supports production-path integration tests. Recording is disabled
/// unless a caller explicitly installs a [`FuelObserver`] on the process.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FuelEpochObservation {
    pub current_fuel: u64,
    pub measured_consumption: u64,
    pub budget: u64,
}

/// Opt-in observer for production fuel decisions and epoch openings.
#[doc(hidden)]
#[derive(Clone)]
pub struct FuelObserver {
    observations: Arc<std::sync::Mutex<Vec<FuelEpochObservation>>>,
    decisions: Arc<std::sync::Mutex<Vec<FuelDecision>>>,
    updates: Arc<std::sync::Mutex<Vec<FuelUpdate>>>,
    slice_boundaries: Arc<std::sync::atomic::AtomicUsize>,
    decision_tx: tokio::sync::watch::Sender<usize>,
}

impl Default for FuelObserver {
    fn default() -> Self {
        let (decision_tx, _decision_rx) = tokio::sync::watch::channel(0);
        Self {
            observations: Arc::default(),
            decisions: Arc::default(),
            updates: Arc::default(),
            slice_boundaries: Arc::default(),
            decision_tx,
        }
    }
}

impl FuelObserver {
    fn record(&self, observation: FuelEpochObservation) {
        self.observations
            .lock()
            .expect("fuel observer lock poisoned")
            .push(observation);
    }

    pub fn observations(&self) -> Vec<FuelEpochObservation> {
        self.observations
            .lock()
            .expect("fuel observer lock poisoned")
            .clone()
    }

    fn record_decision(&self, update: FuelUpdate) {
        let count = {
            let mut decisions = self.decisions.lock().expect("fuel decision lock poisoned");
            decisions.push(update.decision);
            decisions.len()
        };
        self.updates
            .lock()
            .expect("fuel update lock poisoned")
            .push(update);
        self.decision_tx.send_replace(count);
    }

    #[cfg(test)]
    fn updates(&self) -> Vec<FuelUpdate> {
        self.updates
            .lock()
            .expect("fuel update lock poisoned")
            .clone()
    }

    fn record_slice_boundary(&self) {
        let count = self
            .slice_boundaries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        self.decision_tx.send_replace(count);
    }

    async fn wait_for_decision(&self, expected: FuelDecision, occurrence: usize) {
        let mut rx = self.decision_tx.subscribe();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let count = self
                    .decisions
                    .lock()
                    .expect("fuel decision lock poisoned")
                    .iter()
                    .filter(|decision| **decision == expected)
                    .count();
                if count >= occurrence {
                    return;
                }
                rx.changed().await.expect("fuel observer closed");
            }
        })
        .await;
        if result.is_err() {
            let decisions = self.decisions.lock().expect("fuel decision lock poisoned");
            panic!(
                "timed out waiting for fuel decision {expected:?} occurrence {occurrence}; decisions={decisions:?}, slice_boundaries={}",
                self.slice_boundaries
                    .load(std::sync::atomic::Ordering::Relaxed)
            );
        }
    }

    /// Wait until the process has entered one-shot epoch suspension.
    #[doc(hidden)]
    pub async fn wait_for_suspension(&self, occurrence: usize) {
        self.wait_for_decision(FuelDecision::Suspend, occurrence)
            .await;
    }

    /// Return the number of observed one-shot epoch suspensions.
    #[doc(hidden)]
    pub fn suspension_count(&self) -> usize {
        self.decisions
            .lock()
            .expect("fuel decision lock poisoned")
            .iter()
            .filter(|decision| **decision == FuelDecision::Suspend)
            .count()
    }

    #[cfg(test)]
    async fn wait_for_slice_boundaries(&self, expected: usize) {
        let mut rx = self.decision_tx.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while self
                .slice_boundaries
                .load(std::sync::atomic::Ordering::Relaxed)
                < expected
            {
                rx.changed().await.expect("fuel observer closed");
            }
        })
        .await
        .expect("timed out waiting for repeated fuel slice boundaries");
    }
}

impl FuelScheduler {
    fn limits_shape(&self) -> FuelLimitsShape {
        match (self.total_remaining.is_some(), self.epoch_limit.is_some()) {
            (false, false) => FuelLimitsShape::None,
            (true, false) => FuelLimitsShape::Lifetime,
            (false, true) => FuelLimitsShape::Epoch,
            (true, true) => FuelLimitsShape::Both,
        }
    }

    /// Use a fixed desired quantum, capped at [`MAX_FUEL`], with unlimited authority.
    #[must_use]
    pub fn new(desired_quantum: u64) -> Self {
        Self::with_limits(desired_quantum, None, None)
    }

    // A finite epoch starts positive. Only settlement can deplete its balance.
    fn with_limits(
        desired_quantum: u64,
        total_budget: Option<u64>,
        epoch_limit: Option<NonZeroU64>,
    ) -> Self {
        let epoch_limit = epoch_limit.map(NonZeroU64::get);
        Self {
            live_slice: None,
            handoff_at: YIELD_INTERVAL,
            quantum: desired_quantum.min(MAX_FUEL),
            epoch_limit,
            total_remaining: total_budget,
            epoch_remaining: epoch_limit,
        }
    }

    /// Construct a scheduler from a legacy oneshot policy on an unrestricted Executor.
    #[must_use]
    pub fn new_oneshot(total_budget: u64, max_per_epoch: u64, min_per_epoch: u64) -> Self {
        FuelLimits::default().oneshot(total_budget, max_per_epoch, min_per_epoch)
    }

    #[cfg(test)]
    fn initial_grant(&mut self) -> u64 {
        match self.current_decision() {
            FuelDecision::Grant(grant) => {
                self.install_authority_grant(grant);
                grant
            }
            FuelDecision::Suspend | FuelDecision::Exhausted => 0,
        }
    }

    fn available_grant(&self) -> u64 {
        self.quantum
            .min(self.total_remaining.unwrap_or(u64::MAX))
            .min(self.epoch_remaining.unwrap_or(u64::MAX))
    }

    fn current_decision(&self) -> FuelDecision {
        match (self.total_remaining, self.epoch_remaining) {
            (Some(0), _) => FuelDecision::Exhausted,
            (_, Some(0)) => FuelDecision::Suspend,
            _ => FuelDecision::Grant(self.available_grant()),
        }
    }

    #[cfg(test)]
    fn install_authority_grant(&mut self, authority: u64) -> FuelSlice {
        let slice = FuelSlice::new(NonZeroU64::new(authority).unwrap());
        assert!(self.live_slice.replace(slice).is_none());
        slice
    }

    fn debit(&mut self, consumed: u64) {
        if let Some(remaining) = &mut self.total_remaining {
            *remaining = remaining.saturating_sub(consumed);
        }
        if let Some(remaining) = &mut self.epoch_remaining {
            *remaining = remaining.saturating_sub(consumed);
        }
    }

    /// Take the active installation and charge its observed consumption,
    /// including any reserve overshoot, before an epoch opens or a wait starts.
    fn retire(&mut self, current_fuel: u64) -> Option<(FuelSlice, u64)> {
        let slice = self.live_slice.take()?;
        let consumed = slice.consumed(current_fuel);
        self.handoff_at = self.handoff_at.saturating_sub(consumed);
        self.debit(consumed);
        Some((slice, consumed))
    }

    #[cfg(test)]
    fn settle_and_decide(&mut self, current_fuel: u64) -> FuelUpdate {
        FuelUpdate {
            consumed: self
                .retire(current_fuel)
                .map_or(0, |(_, consumed)| consumed),
            decision: self.current_decision(),
        }
    }

    fn open_epoch(&mut self) {
        self.epoch_remaining = self.epoch_limit;
    }

    /// Apply one measured grant retirement in authority ledger tests.
    #[cfg(test)]
    fn settle_test_slice(&mut self, remaining: u64) -> u64 {
        if self.live_slice.is_none() {
            let grant = self.available_grant();
            if grant == 0 {
                return 0;
            }
            self.install_authority_grant(grant);
        }
        let physical_remaining = remaining.saturating_add(YIELD_RESERVE);
        match self.settle_and_decide(physical_remaining).decision {
            FuelDecision::Grant(grant) => {
                self.install_authority_grant(grant);
                grant
            }
            FuelDecision::Suspend | FuelDecision::Exhausted => 0,
        }
    }

    /// Model a flushed hook followed by an epoch opening.
    #[cfg(test)]
    fn on_flushed_epoch_boundary(&mut self, remaining: u64) -> u64 {
        if self.live_slice.is_none() && self.available_grant() > 0 {
            self.install_authority_grant(self.available_grant());
        }
        let physical_remaining = remaining.saturating_add(YIELD_RESERVE);
        self.settle_and_decide(physical_remaining);
        self.open_epoch();
        match self.current_decision() {
            FuelDecision::Grant(grant) => {
                self.install_authority_grant(grant);
                grant
            }
            FuelDecision::Suspend | FuelDecision::Exhausted => 0,
        }
    }

    /// Returns the fixed desired quantum before applying remaining authority.
    pub fn quantum(&self) -> u64 {
        self.quantum
    }
}

/// Previous name for [`FuelScheduler`].
#[deprecated(note = "use FuelScheduler")]
pub type FuelEstimator = FuelScheduler;

type BoxAsyncRead = Box<dyn AsyncRead + Send + Sync + Unpin + 'static>;
type BoxAsyncWrite = Box<dyn AsyncWrite + Send + Sync + Unpin + 'static>;

enum SharedWriterState {
    Ready(Arc<Mutex<BoxAsyncWrite>>),
    Locking(Pin<Box<dyn Future<Output = OwnedMutexGuard<BoxAsyncWrite>> + Send + Sync + 'static>>),
    Locked(OwnedMutexGuard<BoxAsyncWrite>),
    Closed,
}

struct SharedWriter {
    state: SharedWriterState,
}

impl SharedWriter {
    fn new(writer: Arc<Mutex<BoxAsyncWrite>>) -> Self {
        Self {
            state: SharedWriterState::Ready(writer),
        }
    }

    fn poll_lock(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        loop {
            match &mut self.state {
                SharedWriterState::Ready(writer) => {
                    self.state = SharedWriterState::Locking(Box::pin(writer.clone().lock_owned()));
                }
                SharedWriterState::Locking(lock) => match lock.as_mut().poll(cx) {
                    Poll::Ready(guard) => self.state = SharedWriterState::Locked(guard),
                    Poll::Pending => return Poll::Pending,
                },
                SharedWriterState::Locked(_) => return Poll::Ready(()),
                SharedWriterState::Closed => unreachable!("shared writer entered a closed state"),
            }
        }
    }

    fn with_guard<T>(
        &mut self,
        operation: impl FnOnce(Pin<&mut BoxAsyncWrite>) -> Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        let SharedWriterState::Locked(mut guard) =
            std::mem::replace(&mut self.state, SharedWriterState::Closed)
        else {
            unreachable!("shared writer operation requires its lock")
        };
        let result = operation(Pin::new(&mut *guard));
        if result.is_ready() {
            let writer = OwnedMutexGuard::mutex(&guard).clone();
            drop(guard);
            self.state = SharedWriterState::Ready(writer);
        } else {
            self.state = SharedWriterState::Locked(guard);
        }
        result
    }
}

impl AsyncWrite for SharedWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        ready!(self.poll_lock(cx));
        self.with_guard(|mut writer| writer.as_mut().poll_write(cx, bytes))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        ready!(self.poll_lock(cx));
        self.with_guard(|mut writer| writer.as_mut().poll_flush(cx))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        ready!(self.poll_lock(cx));
        self.with_guard(|mut writer| writer.as_mut().poll_shutdown(cx))
    }
}

/// P3 stdio writes directly to the configured host writer.
///
/// Wasmtime 48's buffered `AsyncStdoutStream` reports its queued flush before
/// the background writer completes it. A finite P3 command can then lose its
/// final bytes when Store teardown aborts that writer. This adapter serializes
/// independent P3 handles and preserves `AsyncWrite::poll_flush` completion.
struct FlushGatedStdoutStream {
    writer: Arc<Mutex<BoxAsyncWrite>>,
}

impl FlushGatedStdoutStream {
    fn new(writer: BoxAsyncWrite) -> Self {
        Self {
            writer: Arc::new(Mutex::new(writer)),
        }
    }
}

impl IsTerminal for FlushGatedStdoutStream {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for FlushGatedStdoutStream {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(SharedWriter::new(self.writer.clone()))
    }
}

// Required for WASI IO to work.
pub struct ComponentRunStates {
    pub wasi_ctx: WasiCtx,
    pub resource_table: ResourceTable,
    /// Single-use, capability-granted P3 transport endpoint.
    pub(crate) granted_transport: crate::p3::GrantedTransport,
    /// Cache mode for this process. `None` means no cache (default).
    /// `Shared` shares a global pinset cache; `Isolated` gets a private one.
    /// The staging directory for IPFS content is owned by the cache mode itself:
    /// host-wide shared dir for `Shared`, per-process dir for `Isolated`.
    pub cache_mode: Option<Arc<cache::CacheMode>>,
    /// Owned custom filesystem work for this process.
    pub(crate) filesystem_scope: cache::FsScope,
    /// Cell-local and Host-aggregate filesystem admission for this process.
    pub(crate) filesystem_resources: Arc<cache::CellResources>,
    /// Closing this unique process lifetime rejects new work. The separately
    /// registered finalizer owns actual completion and private-root teardown.
    _filesystem_owner: cache::FsOwner,
    /// Virtual filesystem tree (lazy CID-based resolution).
    /// When `Some`, the guest filesystem is backed by a CidTree
    /// instead of a preopened host directory.
    pub cid_tree: Option<std::sync::Arc<crate::vfs::CidTree>>,
    /// CidTree directory contexts, root routing entries, and private `/tmp` identities.
    ///
    /// The CidTree interceptor uses this execution-context state to delegate
    /// scratch operations to WASI without making the image root writable.
    pub(crate) fs_descriptors: crate::fs_intercept::DescriptorContexts,
    /// Store-owned fuel scheduler and authority ledgers.
    pub fuel_scheduler: FuelScheduler,
    /// Shared Host-lifetime production counts, independent of test observers.
    fuel_metrics: FuelMetricsWriter,
    /// Balance published at direct WASI exit, a Store-retaining refill wait,
    /// or a single completed activation with a normally delivered command result.
    /// A possible guest entry or a new installation invalidates this sample.
    terminal_sample: Option<(FuelBoundary, u64)>,
    /// Epoch subscription paired with this Store's Wasmtime Engine.
    epoch_clock: crate::engine::EpochSubscription,
    /// Latest epoch sequence whose one-shot allowance this Store opened.
    opened_epoch: u64,
    /// Opt-in production callback observations used by integration tests.
    fuel_observer: Option<FuelObserver>,
    /// Present only after explicit trusted-host diagnostic enrollment.
    fuel_inspector: Option<Box<crate::fuel_inspector::Owner>>,
    late_inspection: Option<crate::fuel_inspector::LateOwner>,
    /// The direct WASI exit binding is synchronous and always raises I32Exit.
    /// Its next return can publish a terminal sample without driving the Store.
    wasi_exit: bool,
    /// A Proc poll can cross threads, but only its owner increments this counter.
    process_polls: Arc<AtomicU64>,
    /// Outer poll at the last CallingHost. Positive refill retains the Store
    /// from that libcall entry through delivery of its typed notification.
    calling_host_poll: u64,
    activation: WasmActivation,
    /// Present only for the trusted PID0 process. Ordinary child linkers omit
    /// the corresponding WIT import entirely.
    pub kernel_ready_gate: Option<Arc<authority::KernelReadyGate>>,
    kernel_startup: KernelStartup,
}

/// Opaque ownership for all host filesystem work belonging to one Cell.
///
/// A generation can create this before its run future is polled, retain the
/// completion proof, and inject the ownership into a [`Builder`]. This makes
/// cancellation before first poll close an empty scope successfully while the
/// same proof covers all work once construction starts.
pub struct FilesystemOwnership {
    resources: Arc<cache::CellResources>,
    scope: cache::FsScope,
    owner: cache::FsOwner,
    finalizer: cache::FsFinalizer,
    completion: cache::FsCompletion,
}

impl FilesystemOwnership {
    /// Reserve this Cell's cleanup root before any private filesystem effect.
    pub fn try_new(resources: Arc<cache::CellResources>) -> Result<Self, cache::AdmissionError> {
        let (scope, owner, finalizer, completion) = resources.host().try_filesystem_scope()?;
        Ok(Self {
            resources,
            scope,
            owner,
            finalizer,
            completion,
        })
    }

    pub fn completion(&self) -> cache::FsCompletion {
        self.completion.clone()
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn test_resources(&self) -> &Arc<cache::CellResources> {
        &self.resources
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn test_scope(&self) -> &cache::FsScope {
        &self.scope
    }

    #[cfg(test)]
    fn test() -> Self {
        static HOST: std::sync::OnceLock<Arc<cache::HostResources>> = std::sync::OnceLock::new();
        let host = HOST.get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("test Host runtime");
            let (owner, host) = cache::HostFsOwner::start(
                runtime.handle().clone(),
                cache::HostLimits::new(4_096, 1_025, 1_024).unwrap(),
            )
            .expect("test Host filesystem owner");
            // One process-wide fixture keeps unit constructors explicit while
            // allowing synchronous Builder-shape tests to share the same Host.
            Box::leak(Box::new(runtime));
            Box::leak(Box::new(owner));
            host
        });
        Self::try_new(cache::CellResources::new(
            Arc::clone(host),
            cache::CellLimits::default(),
        ))
        .expect("test filesystem root")
    }

    fn into_parts(
        self,
    ) -> (
        Arc<cache::CellResources>,
        cache::FsScope,
        cache::FsOwner,
        cache::FsFinalizer,
        cache::FsCompletion,
    ) {
        (
            self.resources,
            self.scope,
            self.owner,
            self.finalizer,
            self.completion,
        )
    }
}

impl ComponentRunStates {
    fn latest_unopened_epoch(&self) -> Option<u64> {
        let latest = self.epoch_clock.current_epoch();
        (latest > self.opened_epoch).then_some(latest)
    }

    fn open_epoch(&mut self, epoch: u64) -> bool {
        if epoch <= self.opened_epoch {
            return false;
        }
        self.opened_epoch = epoch;
        self.fuel_scheduler.open_epoch();
        self.fuel_metrics.flush();
        true
    }

    fn open_latest_epoch(&mut self) -> Option<u64> {
        let epoch = self.latest_unopened_epoch()?;
        self.open_epoch(epoch).then_some(epoch)
    }
}

impl pid0_runtime::wetware::kernel_runtime::readiness::Host for ComponentRunStates {
    fn kernel_ready(
        &mut self,
    ) -> Result<(), pid0_runtime::wetware::kernel_runtime::readiness::ReadyError> {
        let gate = self
            .kernel_ready_gate
            .as_ref()
            .expect("kernel readiness import installed without gate");
        match &self.kernel_startup {
            KernelStartup::AwaitingReady(startup)
                if tokio::time::Instant::now() < startup.deadline => {}
            KernelStartup::Running => return commit_kernel_ready(gate),
            _ => {
                return Err(
                    pid0_runtime::wetware::kernel_runtime::readiness::ReadyError::StaleGeneration,
                )
            }
        }
        commit_kernel_ready(gate)?;
        if let KernelStartup::AwaitingReady(pending) =
            std::mem::replace(&mut self.kernel_startup, KernelStartup::Running)
        {
            let _ = pending.committed.send(());
        }
        Ok(())
    }
}

impl routing_key_runtime::wetware::routing::key::Host for ComponentRunStates {
    fn derive(&mut self, data: Vec<u8>) -> String {
        crate::routing_key::derive(&data).to_string()
    }
}

fn commit_kernel_ready(
    gate: &authority::KernelReadyGate,
) -> Result<(), pid0_runtime::wetware::kernel_runtime::readiness::ReadyError> {
    use authority::KernelReadyError;
    use pid0_runtime::wetware::kernel_runtime::readiness::ReadyError;

    match gate.kernel_ready() {
        Ok(()) => Ok(()),
        Err(KernelReadyError::StaleGeneration | KernelReadyError::NotBound) => {
            Err(ReadyError::StaleGeneration)
        }
    }
}

fn add_routing_key_to_linker(linker: &mut Linker<ComponentRunStates>) -> Result<()> {
    routing_key_runtime::KeyClient::add_to_linker::<ComponentRunStates, HasSelf<ComponentRunStates>>(
        linker,
        |state| state,
    )?;
    Ok(())
}

fn add_pid0_readiness_to_linker(linker: &mut Linker<ComponentRunStates>) -> Result<()> {
    pid0_runtime::wetware::kernel_runtime::readiness::add_to_linker::<
        ComponentRunStates,
        HasSelf<ComponentRunStates>,
    >(linker, |state| state)?;
    Ok(())
}

// Required for WASI IO to work.
impl WasiView for ComponentRunStates {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi_ctx,
            table: &mut self.resource_table,
        }
    }
}

impl crate::p3::TransportHostState for ComponentRunStates {
    fn granted_transport(&mut self) -> &mut crate::p3::GrantedTransport {
        &mut self.granted_transport
    }
}

struct ProcInit {
    env: Vec<String>,
    args: Vec<String>,
    program: Program,
    runtime_engine: Option<crate::engine::RuntimeEngine>,
    stdin: BoxAsyncRead,
    stdout: BoxAsyncWrite,
    stderr: BoxAsyncWrite,
    granted_transport: crate::p3::GrantedTransport,
    cache_mode: Option<cache::CacheMode>,
    mode: ConstructionMode,
    fuel_scheduler: FuelScheduler,
    fuel_observer: Option<FuelObserver>,
    filesystem_resources: Arc<cache::CellResources>,
    filesystem_scope: cache::FsScope,
    filesystem_owner: cache::FsOwner,
    #[cfg(test)]
    fail_after_filesystem_setup: bool,
}

enum ConstructionMode {
    Ordinary,
    Kernel {
        root: Arc<crate::vfs::CidTree>,
        readiness_gate: Arc<authority::KernelReadyGate>,
    },
}

struct PreparedProcessFilesystem {
    wasi: WasiCtx,
    #[allow(dead_code)]
    image_root_path: Option<std::path::PathBuf>,
    #[allow(dead_code)]
    scratch_path: std::path::PathBuf,
}

fn configure_process_filesystem(
    mut wasi_builder: WasiCtxBuilder,
    cid_tree_staging: Option<std::path::PathBuf>,
    filesystem_resources: Arc<cache::CellResources>,
    filesystem_scope: cache::FsScope,
    setup: cache::ForegroundTransaction,
) -> Result<PreparedProcessFilesystem> {
    #[cfg(any(test, feature = "test-support"))]
    filesystem_scope.test_event(
        cache::FilesystemOperation::ProcessSetup,
        cache::FsTestStage::Started,
        None,
    );
    crate::fs_intercept::install_native_filesystem_hook(
        &mut wasi_builder,
        Arc::clone(&filesystem_resources),
        filesystem_scope.clone(),
    );
    let image_root_path = if let Some(staging) = cid_tree_staging {
        wasi_builder
            .preopened_dir(&staging, "/", FsPerms::ReadOnly)
            .map_err(|e| anyhow!("failed to preopen CidTree staging dir at /: {e}"))?;
        tracing::debug!(
            staging = %staging.display(),
            "Mounted CidTree staging at / (fs_intercept routes via virtual FS)"
        );
        None
    } else {
        let cleanup = setup.try_cleanup_phase()?;
        let root = tempfile::TempDir::new()
            .map_err(|e| anyhow!("failed to create private process image root: {e}"))?;
        let root_path = root.path().to_owned();
        #[cfg(any(test, feature = "test-support"))]
        let cleanup_scope = filesystem_scope.clone();
        #[cfg(any(test, feature = "test-support"))]
        let cleanup_path = root_path.clone();
        filesystem_scope
            .own_cleanup_from_phase(
                cleanup,
                cache::FilesystemOperation::ProcessCleanup,
                move || {
                    #[cfg(any(test, feature = "test-support"))]
                    cleanup_scope.test_event(
                        cache::FilesystemOperation::ProcessCleanup,
                        cache::FsTestStage::CleanupStarted,
                        Some(cleanup_path.clone()),
                    );
                    let result = root.close();
                    #[cfg(any(test, feature = "test-support"))]
                    cleanup_scope.test_event(
                        cache::FilesystemOperation::ProcessCleanup,
                        cache::FsTestStage::Completed,
                        Some(cleanup_path),
                    );
                    result
                },
            )
            .map_err(|e| anyhow!(e))?;
        wasi_builder
            .preopened_dir(&root_path, "/", FsPerms::ReadOnly)
            .map_err(|e| anyhow!("failed to preopen private image root at /: {e}"))?;
        Some(root_path)
    };

    let cleanup = setup.try_cleanup_phase()?;
    let scratch = tempfile::TempDir::new()
        .map_err(|e| anyhow!("failed to create private process scratch: {e}"))?;
    let scratch_path = scratch.path().to_owned();
    #[cfg(any(test, feature = "test-support"))]
    let cleanup_scope = filesystem_scope.clone();
    #[cfg(any(test, feature = "test-support"))]
    let cleanup_path = scratch_path.clone();
    filesystem_scope
        .own_cleanup_from_phase(
            cleanup,
            cache::FilesystemOperation::ProcessCleanup,
            move || {
                #[cfg(any(test, feature = "test-support"))]
                cleanup_scope.test_event(
                    cache::FilesystemOperation::ProcessCleanup,
                    cache::FsTestStage::CleanupStarted,
                    Some(cleanup_path.clone()),
                );
                let result = scratch.close();
                #[cfg(any(test, feature = "test-support"))]
                cleanup_scope.test_event(
                    cache::FilesystemOperation::ProcessCleanup,
                    cache::FsTestStage::Completed,
                    Some(cleanup_path),
                );
                result
            },
        )
        .map_err(|e| anyhow!(e))?;
    wasi_builder
        .preopened_dir(&scratch_path, "/tmp", FsPerms::ReadWrite)
        .map_err(|e| anyhow!("failed to preopen private process scratch at /tmp: {e}"))?;

    Ok(PreparedProcessFilesystem {
        wasi: wasi_builder.build(),
        image_root_path,
        scratch_path,
    })
}

/// Link the production P3 authority surface without registering sockets.
fn add_p3_wasi_to_linker(linker: &mut Linker<ComponentRunStates>) -> Result<()> {
    use wasmtime_wasi::cli::{WasiCli, WasiCliView};
    use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView};
    use wasmtime_wasi::filesystem::{WasiFilesystem, WasiFilesystemView};
    use wasmtime_wasi::p3::bindings::{cli, clocks, filesystem, random};
    use wasmtime_wasi::random::{WasiRandom, WasiRandomView};

    let cli = <ComponentRunStates as WasiCliView>::cli;
    cli::exit::add_to_linker::<_, WasiCli>(linker, |state| {
        state.wasi_exit = true;
        state.cli()
    })?;
    cli::environment::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::stdin::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::stdout::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::stderr::add_to_linker::<_, WasiCli>(linker, cli)?;
    // Rust's `IsTerminal` implementation imports these query interfaces.
    // Ordinary Cells receive no terminal resources from their `WasiCtx`.
    cli::terminal_input::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::terminal_output::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::terminal_stdin::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::terminal_stdout::add_to_linker::<_, WasiCli>(linker, cli)?;
    cli::terminal_stderr::add_to_linker::<_, WasiCli>(linker, cli)?;

    let clocks = <ComponentRunStates as WasiClocksView>::clocks;
    clocks::types::add_to_linker::<_, WasiClocks>(linker, clocks)?;
    clocks::monotonic_clock::add_to_linker::<_, WasiClocks>(linker, clocks)?;
    clocks::system_clock::add_to_linker::<_, WasiClocks>(linker, clocks)?;

    let filesystem = <ComponentRunStates as WasiFilesystemView>::filesystem;
    filesystem::types::add_to_linker::<_, WasiFilesystem>(linker, filesystem)?;
    filesystem::preopens::add_to_linker::<_, WasiFilesystem>(linker, filesystem)?;

    let random = <ComponentRunStates as WasiRandomView>::random;
    random::random::add_to_linker::<_, WasiRandom>(linker, random)?;
    random::insecure_seed::add_to_linker::<_, WasiRandom>(linker, random)?;
    Ok(())
}

/// The same host interface configuration serves static preparation and execution.
fn production_linker(
    engine: &wasmtime::Engine,
    kernel: bool,
    intercept_filesystem: bool,
) -> Result<Linker<ComponentRunStates>> {
    let mut linker = Linker::new(engine);
    add_p3_wasi_to_linker(&mut linker)?;
    crate::p3::add_transport_to_linker(&mut linker)?;
    add_routing_key_to_linker(&mut linker)?;
    if kernel {
        add_pid0_readiness_to_linker(&mut linker)?;
    }
    if intercept_filesystem {
        crate::fs_intercept::override_p3_filesystem_linker(&mut linker)?;
    }
    Ok(linker)
}

const KERNEL_BOOT: &str = "wetware:kernel-runtime/boot@1.0.0";
const KERNEL_STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Operator-visible startup cause. The message never includes guest-controlled text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KernelStartupFailure(&'static str);

impl std::fmt::Display for KernelStartupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for KernelStartupFailure {}

const STARTUP_TIMEOUT: KernelStartupFailure =
    KernelStartupFailure("kernel startup timed out before kernel_ready");

enum KernelStartup {
    Initializing,
    AwaitingReady(PendingKernelReady),
    Running,
}

struct PendingKernelReady {
    deadline: tokio::time::Instant,
    committed: tokio::sync::oneshot::Sender<()>,
}

fn validate_command(
    component: &Component,
    linker: &Linker<ComponentRunStates>,
    kernel: bool,
) -> Result<WasiCliCommandPre<ComponentRunStates>> {
    if kernel {
        let engine = component.engine();
        let ty = component.component_type();
        for (interface, member) in [
            ("wetware:transport/connection@0.2.0", "open"),
            ("wetware:kernel-runtime/readiness@1.0.0", "kernel-ready"),
        ] {
            let imported = ty.imports(engine).find(|(name, _)| *name == interface);
            let present = match imported {
                Some((_, import)) => match import.ty {
                    ComponentItem::ComponentInstance(instance) => instance
                        .get_export(engine, member)
                        .is_some_and(|export| matches!(export.ty, ComponentItem::ComponentFunc(_))),
                    _ => false,
                },
                None => false,
            };
            anyhow::ensure!(present, "kernel must import function {interface}#{member}");
        }
    }
    // The production linker checks import types. CommandPre only looks up
    // nested export indices; its generated load() checks types after guest
    // instantiation. Front-load that check for PID0 without creating a Store.
    let pre = linker.instantiate_pre(component)?;
    if kernel {
        let engine = component.engine();
        let ty = component.component_type();
        let Some(ComponentItem::ComponentInstance(command)) = ty
            .get_export(engine, "wasi:cli/run@0.3.0")
            .map(|item| item.ty)
        else {
            anyhow::bail!("kernel must export instance wasi:cli/run@0.3.0");
        };
        let Some(ComponentItem::ComponentFunc(run)) =
            command.get_export(engine, "run").map(|item| item.ty)
        else {
            anyhow::bail!("kernel must export function wasi:cli/run@0.3.0#run");
        };
        anyhow::ensure!(run.async_(), "wasi:cli/run@0.3.0#run must be async");
        run.typecheck::<(), (std::result::Result<(), ()>,)>(&pre.instance_type())
            .map_err(|error| anyhow!("wasi:cli/run@0.3.0#run signature: {error:#}"))?;
        let Some(ComponentItem::ComponentInstance(boot)) = ty
            .exports(engine)
            .find(|(name, _)| *name == KERNEL_BOOT)
            .map(|(_, item)| item.ty)
        else {
            anyhow::bail!("kernel must export function {KERNEL_BOOT}#initialize");
        };
        let Some(ComponentItem::ComponentFunc(initialize)) =
            boot.get_export(engine, "initialize").map(|item| item.ty)
        else {
            anyhow::bail!("kernel must export function {KERNEL_BOOT}#initialize");
        };
        anyhow::ensure!(
            !initialize.async_(),
            "{KERNEL_BOOT}#initialize must be synchronous"
        );
        initialize
            .typecheck::<(), (std::result::Result<(), ()>,)>(&pre.instance_type())
            .map_err(|error| {
                anyhow!("{KERNEL_BOOT}#initialize expected func() -> result: {error:#}")
            })?;
    }
    Ok(WasiCliCommandPre::new(pre)?)
}

/// Stage at which static kernel preparation failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KernelValidationFailure {
    SizeLimit,
    InvalidComponent,
    /// Native compilation failed without a typed Wasm validation error.
    Compilation,
    Compatibility,
}

/// A static preparation failure with its original diagnostic chain.
#[derive(Debug)]
pub struct KernelValidationError {
    kind: KernelValidationFailure,
    source: anyhow::Error,
}

impl KernelValidationError {
    pub fn kind(&self) -> KernelValidationFailure {
        self.kind
    }
}

impl std::fmt::Display for KernelValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "kernel preparation failed ({:?}): {}",
            self.kind, self.source
        )
    }
}

impl std::error::Error for KernelValidationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Immutable kernel validated against the exact production host interfaces.
///
/// Creation compiles and checks types, but creates no Store, filesystem owner,
/// transport grant, readiness gate, or executable guest instance. The runtime
/// CID identifies the exact input bytes, independently of a UnixFS file CID.
/// Callers retain their verified source-file and effective-root identities.
pub struct ValidatedKernel {
    pre: WasiCliCommandPre<ComponentRunStates>,
    engine: Arc<wasmtime::Engine>,
    runtime_cid: cid::Cid,
}

impl ValidatedKernel {
    /// Compile synchronously. Dropping an async waiter cannot stop this call.
    pub fn compile(
        runtime_engine: &crate::engine::RuntimeEngine,
        wasm: &[u8],
    ) -> std::result::Result<Self, KernelValidationError> {
        check_component_size(wasm).map_err(|source| KernelValidationError {
            kind: KernelValidationFailure::SizeLimit,
            source,
        })?;
        let engine = runtime_engine.engine();
        let component = crate::engine::compile_component(&engine, wasm).map_err(|error| {
            let source: anyhow::Error = error.into();
            // Wasmtime reports a core-module/component mismatch as an untyped
            // error. Its own parser's header predicate classifies that case;
            // the canonical compiler still performs all binary validation.
            let kind = if !wasmparser::Parser::is_component(wasm)
                || source
                    .downcast_ref::<wasmparser::BinaryReaderError>()
                    .is_some()
            {
                KernelValidationFailure::InvalidComponent
            } else {
                KernelValidationFailure::Compilation
            };
            KernelValidationError { kind, source }
        })?;
        let pre = production_linker(&engine, true, true)
            .and_then(|linker| validate_command(&component, &linker, true))
            .map_err(|source| KernelValidationError {
                kind: KernelValidationFailure::Compatibility,
                source,
            })?;
        Ok(Self {
            pre,
            engine,
            runtime_cid: crate::routing_key::derive(wasm),
        })
    }

    pub fn runtime_cid(&self) -> cid::Cid {
        self.runtime_cid
    }
}

fn check_component_size(bytes: &[u8]) -> Result<()> {
    anyhow::ensure!(
        bytes.len() <= crate::sched::MAX_COMPONENT_BYTES,
        "component exceeds the executable size limit: {} bytes, maximum {}",
        bytes.len(),
        crate::sched::MAX_COMPONENT_BYTES
    );
    Ok(())
}

/// Statically validate an ordinary command with the production child linker.
/// This does not instantiate guest code or grant filesystem/transport authority.
pub fn validate_component(
    runtime_engine: &crate::engine::RuntimeEngine,
    wasm: &[u8],
) -> Result<()> {
    check_component_size(wasm)?;
    let engine = runtime_engine.engine();
    let component = crate::engine::compile_component(&engine, wasm)?;
    let linker = production_linker(&engine, false, true)?;
    validate_command(&component, &linker, false)?;
    Ok(())
}

fn install_fuel_hooks(store: &mut Store<ComponentRunStates>) {
    store.call_hook(observe_call);
    store.fuel_refill_hook_async(|ctx| Box::pin(on_fuel_refill(ctx)));
}

// This synchronous hook never decides or installs fuel. The typed refill
// compares outer polls across its Store-retaining libcall. Direct WASI exit
// and a single normally completed activation can supply terminal evidence.
fn observe_call(
    mut ctx: StoreContextMut<'_, ComponentRunStates>,
    hook: CallHook,
) -> wasmtime::Result<()> {
    let state = ctx.data_mut();
    if hook.exiting_host() {
        state.terminal_sample = None;
    }
    match hook {
        CallHook::CallingWasm => {
            state.activation = if state.activation == WasmActivation::Fresh {
                WasmActivation::Inside
            } else {
                WasmActivation::Ineligible
            }
        }
        CallHook::ReturningFromWasm if state.activation == WasmActivation::Inside => {
            state.activation = WasmActivation::Returned
        }
        CallHook::CallingHost => {
            state.calling_host_poll = state.process_polls.load(Ordering::Relaxed)
        }
        CallHook::ReturningFromHost if std::mem::take(&mut state.wasi_exit) => {
            ctx.data_mut().terminal_sample = ctx
                .get_fuel()
                .ok()
                .map(|fuel| (FuelBoundary::WasiExit, fuel));
        }
        _ => {}
    }
    Ok(())
}

// Only Store-retaining callbacks and the original Proc driver await this handoff.
async fn handoff_if_due(scheduler: &mut FuelScheduler, consumed: u64) {
    if consumed >= scheduler.handoff_at {
        let mut yielded = false;
        std::future::poll_fn(|cx| {
            if yielded {
                Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
        scheduler.handoff_at = consumed + YIELD_INTERVAL;
    }
}

async fn on_fuel_refill(mut ctx: StoreContextMut<'_, ComponentRunStates>) -> wasmtime::Result<()> {
    ctx.data_mut().accept_fuel_selection();
    let slice = ctx
        .data()
        .fuel_scheduler
        .live_slice
        .ok_or_else(|| wasmtime::Error::msg("fuel refill without a live grant"))?;
    if let Some(observer) = &ctx.data().fuel_observer {
        observer.record_slice_boundary();
    }
    let remaining = ctx.get_fuel()?;
    let consumed = slice.consumed(remaining);
    let state = ctx.data_mut();
    if state.process_polls.load(Ordering::Relaxed) != state.calling_host_poll {
        // out_of_gas has retained the Store since CallingHost. No guest
        // (including a P3 sibling) ran between that observation and this
        // new outer poll. All observed charge precedes the proven handoff.
        state.fuel_scheduler.handoff_at = consumed + YIELD_INTERVAL;
    }
    let available = slice.authority.get().saturating_sub(consumed);
    if available > 0 && ctx.data().latest_unopened_epoch().is_none() {
        if consumed >= ctx.data().fuel_scheduler.handoff_at {
            // KeepStore excludes guest work throughout this pending callback.
            ctx.data_mut().terminal_sample = Some((FuelBoundary::Slice, remaining));
            handoff_if_due(&mut ctx.data_mut().fuel_scheduler, consumed).await;
            ctx.data_mut().terminal_sample = None;
        }
        if ctx.data().latest_unopened_epoch().is_none() {
            let distance = ctx.data().fuel_scheduler.handoff_at - consumed;
            ctx.fuel_async_yield_interval(Some(available.min(distance)))?;
            if ctx.data().fuel_inspector.is_some() {
                service_fuel_inspection(&mut ctx);
            }
            return Ok(());
        }
    }
    settle_and_apply_fuel_boundary(&mut ctx, remaining, FuelBoundary::Slice).await
}

async fn settle_and_apply_fuel_boundary(
    ctx: &mut StoreContextMut<'_, ComponentRunStates>,
    remaining: u64,
    boundary: FuelBoundary,
) -> wasmtime::Result<()> {
    let decision = settle_fuel_boundary(ctx, remaining, boundary);
    apply_fuel_decision(ctx, decision).await
}

fn settle_fuel_boundary(
    ctx: &mut StoreContextMut<'_, ComponentRunStates>,
    remaining: u64,
    boundary: FuelBoundary,
) -> FuelDecision {
    let state = ctx.data_mut();
    let consumed = retire_fuel(state, remaining, boundary);
    let opened_epoch = state.open_latest_epoch();
    let update = FuelUpdate {
        consumed,
        decision: state.fuel_scheduler.current_decision(),
    };
    if opened_epoch.is_some() {
        ctx.set_epoch_deadline(1);
        if let Some(observer) = ctx.data().fuel_observer.as_ref() {
            observer.record(FuelEpochObservation {
                current_fuel: remaining,
                measured_consumption: update.consumed,
                budget: match update.decision {
                    FuelDecision::Grant(grant) => grant,
                    FuelDecision::Suspend | FuelDecision::Exhausted => 0,
                },
            });
        }
    }
    if let Some(observer) = ctx.data().fuel_observer.as_ref() {
        observer.record_decision(update);
    }
    tracing::debug!(consumed = update.consumed, remaining, "fuel.boundary");
    update.decision
}

fn retire_fuel(state: &mut ComponentRunStates, remaining: u64, boundary: FuelBoundary) -> u64 {
    let retirement = state.fuel_scheduler.retire(remaining);
    if let Some((slice, consumed)) = retirement {
        state
            .fuel_metrics
            .record_settled(state.fuel_scheduler.limits_shape(), consumed);
        if state.fuel_inspector.is_some() {
            record_inspected_settlement(state, slice, consumed, remaining, boundary);
        }
    }
    retirement.map_or(0, |(_, consumed)| consumed)
}

async fn wait_for_epoch(
    ctx: &mut StoreContextMut<'_, ComponentRunStates>,
    mut suspended: bool,
) -> wasmtime::Result<bool> {
    let state = ctx.data_mut();
    let shape = state.fuel_scheduler.limits_shape();
    let metrics = &state.fuel_metrics;
    let mut changed = std::pin::pin!(state.epoch_clock.changed());
    std::future::poll_fn(|cx| {
        // Tokio can first yield for its cooperative budget. Count only
        // a real wait, once across repeated polls and stale notifications.
        let has_budget = tokio::task::coop::has_budget_remaining();
        let poll = changed.as_mut().poll(cx);
        if has_budget && poll.is_pending() && !suspended {
            metrics.record_suspend(shape);
            suspended = true;
        }
        poll
    })
    .await
    .map_err(|_| wasmtime::Error::msg("epoch clock closed while one-shot Cell was suspended"))?;
    Ok(suspended)
}

#[expect(
    clippy::manual_async_fn,
    reason = "the explicit Send bound is required to spawn the Cell future across crates (rust-lang/rust#100013)"
)]
fn apply_fuel_decision<'a, 'store: 'a>(
    ctx: &'a mut StoreContextMut<'store, ComponentRunStates>,
    mut decision: FuelDecision,
) -> impl Future<Output = wasmtime::Result<()>> + Send + 'a + use<'a, 'store> {
    async move {
        let mut suspended = false;
        loop {
            match decision {
                FuelDecision::Grant(grant) => {
                    handoff_if_due(&mut ctx.data_mut().fuel_scheduler, 0).await;
                    return install_fuel_slice(ctx, grant);
                }
                FuelDecision::Exhausted => return Err(exhausted_fuel(ctx, None)),
                FuelDecision::Suspend => {
                    ctx.data_mut().fuel_metrics.flush();
                    if ctx.data_mut().open_latest_epoch().is_some() {
                        ctx.set_epoch_deadline(1);
                    } else {
                        suspended = if ctx.data().fuel_inspector.is_some()
                            || ctx.data().late_inspection.is_some()
                        {
                            wait_for_inspected_epoch(ctx, suspended).await?
                        } else {
                            wait_for_epoch(ctx, suspended).await?
                        };
                    }
                    decision = ctx.data().fuel_scheduler.current_decision();
                }
            }
        }
    }
}

fn exhausted_fuel(
    ctx: &mut StoreContextMut<'_, ComponentRunStates>,
    terminal: Option<TerminalFuel>,
) -> wasmtime::Error {
    let state = ctx.data_mut();
    state.accept_fuel_selection();
    state.fuel_metrics.flush();
    state
        .fuel_metrics
        .record_exhausted(state.fuel_scheduler.limits_shape());
    if let Some(owner) = &mut state.fuel_inspector {
        owner.state = crate::fuel_inspector::FuelState::Exhausted;
        let mut snapshot = capture_fuel_snapshot(ctx);
        // Finalization can debit a lower bound without a physical spill witness.
        if matches!(
            terminal,
            Some(TerminalFuel::LowerBound(_) | TerminalFuel::Unavailable)
        ) {
            snapshot.physical_remaining = None;
        }
        let owner = ctx.data().fuel_inspector.as_ref().unwrap();
        owner.record_exhaustion(snapshot, terminal);
        if terminal.is_none() {
            service_fuel_inspection(ctx);
        }
    }
    wasmtime::Error::msg("one-shot total fuel authority exhausted")
}

fn install_fuel_slice(
    ctx: &mut StoreContextMut<'_, ComponentRunStates>,
    authority: u64,
) -> wasmtime::Result<()> {
    wasmtime::ensure!(
        ctx.data().fuel_scheduler.live_slice.is_none(),
        "previous fuel installation is still live"
    );
    let authority = NonZeroU64::new(authority)
        .ok_or_else(|| wasmtime::Error::msg("fuel_async_yield_interval must not be 0"))?;
    let slice = FuelSlice::new(authority);
    ctx.fuel_async_yield_interval(Some(
        slice.initial_interval(ctx.data().fuel_scheduler.handoff_at),
    ))?;
    ctx.set_fuel(slice.physical())?;
    let state = ctx.data_mut();
    state.fuel_scheduler.live_slice = Some(slice);
    state.terminal_sample = None;
    if state.fuel_inspector.is_some() {
        record_inspected_grant(ctx, slice);
        service_fuel_inspection(ctx);
    }
    let state = ctx.data();
    state
        .fuel_metrics
        .record_grant(state.fuel_scheduler.limits_shape());
    Ok(())
}

// Only an enrolled Store records receipts or serves inspection requests.
// Capturing is read-only: it never settles, opens an epoch, or installs fuel.
// Call only at a confirmed flushed boundary after successful application, or
// while an actual epoch wait owns the Store. A failed installation never serves a snapshot.
fn capture_fuel_snapshot(
    ctx: &StoreContextMut<'_, ComponentRunStates>,
) -> crate::fuel_inspector::FuelInspectionSnapshot {
    use crate::fuel_inspector::FuelInspectionSnapshot;
    let state = ctx.data();
    let owner = state.fuel_inspector.as_ref().expect("inspector attached");
    let scheduler = &state.fuel_scheduler;
    FuelInspectionSnapshot {
        identity: owner.identity,
        captured_at: std::time::Instant::now(),
        policy: scheduler.limits_shape().into(),
        state: owner.state,
        desired_quantum: scheduler.quantum,
        authority_grant: scheduler
            .live_slice
            .map_or(0, |slice| slice.authority.get()),
        physical_accounting_baseline: scheduler
            .live_slice
            .map(FuelSlice::physical)
            .or_else(|| {
                owner
                    .last_settlement
                    .map(|settled| settled.physical_remaining)
            })
            .unwrap_or(0),
        physical_remaining: ctx.get_fuel().ok(),
        yield_reserve: YIELD_RESERVE,
        opened_epoch: state.opened_epoch,
        pending_epoch: None,
        published_epoch: state.epoch_clock.current_epoch(),
        total_remaining: scheduler.total_remaining,
        epoch_remaining: scheduler.epoch_remaining,
        epoch_limit: scheduler.epoch_limit,
        last_settlement: owner.last_settlement,
        last_applied_grant: owner.last_applied_grant,
    }
}

fn service_fuel_inspection(ctx: &mut StoreContextMut<'_, ComponentRunStates>) {
    if let Some(request) = ctx
        .data_mut()
        .fuel_inspector
        .as_mut()
        .expect("inspector attached")
        .try_request()
    {
        respond_to_fuel_inspection(ctx, request);
    }
}

fn respond_to_fuel_inspection(
    ctx: &StoreContextMut<'_, ComponentRunStates>,
    request: crate::fuel_inspector::Request,
) {
    if !request.is_closed() && !request.is_expired() {
        request.respond(capture_fuel_snapshot(ctx));
    }
}

fn record_inspected_settlement(
    state: &mut ComponentRunStates,
    slice: FuelSlice,
    consumed: u64,
    remaining: u64,
    boundary: FuelBoundary,
) {
    use crate::fuel_inspector::LastSettlement;
    state
        .fuel_inspector
        .as_mut()
        .expect("inspector attached")
        .last_settlement = Some(LastSettlement {
        consumed,
        physical_before: slice.physical(),
        physical_remaining: remaining,
        authority_before: slice.authority.get(),
        epoch: state.opened_epoch,
        boundary,
    });
}

fn record_inspected_grant(ctx: &mut StoreContextMut<'_, ComponentRunStates>, slice: FuelSlice) {
    use crate::fuel_inspector::{AppliedGrant, FuelState};
    let state = ctx.data_mut();
    let scheduler = &state.fuel_scheduler;
    let owner = state.fuel_inspector.as_mut().expect("inspector attached");
    owner.last_applied_grant = Some(AppliedGrant {
        authority: slice.authority.get(),
        physical: slice.physical(),
        yield_interval: slice.initial_interval(scheduler.handoff_at),
        desired_quantum: scheduler.quantum,
        total_remaining: scheduler.total_remaining,
        epoch_remaining: scheduler.epoch_remaining,
        opened_epoch: state.opened_epoch,
    });
    owner.state = FuelState::Running;
}

async fn wait_for_inspected_epoch(
    ctx: &mut StoreContextMut<'_, ComponentRunStates>,
    mut suspended: bool,
) -> wasmtime::Result<bool> {
    // watch::changed is cancellation-safe. Recreating its future after serving
    // a diagnostic request neither consumes a tick nor opens an allowance.
    loop {
        enum Wake {
            Epoch,
            Selection,
            Detached,
            Request(crate::fuel_inspector::Request),
        }
        let wake = {
            let state = ctx.data_mut();
            let shape = state.fuel_scheduler.limits_shape();
            let mut owner = state.fuel_inspector.as_mut();
            let can_detach = state.late_inspection.is_some();
            let mut selection = std::pin::pin!(async {
                match &mut state.late_inspection {
                    Some(late) => late.changed().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let metrics = &state.fuel_metrics;
            let mut changed = std::pin::pin!(state.epoch_clock.changed());
            std::future::poll_fn(|cx| {
                let has_budget = tokio::task::coop::has_budget_remaining();
                match changed.as_mut().poll(cx) {
                    Poll::Ready(result) => Poll::Ready(result.map(|_| Wake::Epoch)),
                    Poll::Pending => {
                        if has_budget {
                            if !suspended {
                                metrics.record_suspend(shape);
                                suspended = true;
                            }
                            if let Some(owner) = &mut owner {
                                owner.state = crate::fuel_inspector::FuelState::Suspended;
                            }
                        }
                        // A cooperative-budget yield is not evidence of an
                        // epoch wait. Defer capture until the real wait polls.
                        if !suspended {
                            return Poll::Pending;
                        }
                        if selection.as_mut().poll(cx).is_ready() {
                            return Poll::Ready(Ok(Wake::Selection));
                        }
                        let Some(owner) = &mut owner else {
                            return Poll::Pending;
                        };
                        match owner.poll_request(cx) {
                            Poll::Ready(Some(request)) => Poll::Ready(Ok(Wake::Request(request))),
                            Poll::Ready(None) if can_detach => Poll::Ready(Ok(Wake::Detached)),
                            // Closed readers must not turn this wait into a loop.
                            Poll::Ready(None) | Poll::Pending => Poll::Pending,
                        }
                    }
                }
            })
            .await
            .map_err(|_| {
                wasmtime::Error::msg("epoch clock closed while one-shot Cell was suspended")
            })?
        };
        match wake {
            Wake::Detached => ctx.data_mut().fuel_inspector = None,
            Wake::Selection => {
                let state = ctx.data_mut();
                state.fuel_inspector = state.late_inspection.as_mut().unwrap().take();
            }
            Wake::Request(request) => {
                respond_to_fuel_inspection(ctx, request);
                // Bound work per owner poll even under a repeatedly rearmed
                // reader. This yield is restricted to the enabled wait path.
                tokio::task::yield_now().await;
            }
            Wake::Epoch => return Ok(suspended),
        }
    }
}

fn install_epoch_fuel_callback(store: &mut Store<ComponentRunStates>) {
    store.epoch_deadline_callback(|mut ctx| {
        let current_epoch = ctx.data().epoch_clock.engine_epoch();
        if current_epoch > ctx.data().opened_epoch {
            ctx.data_mut().accept_fuel_selection();
            // In the pinned compiler both epoch-check sites first check fuel.
            // The active interval is positive and no Wasm runs between checks.
            // Opening the new epoch restores a positive epoch allowance.
            let remaining = ctx.get_fuel()?;
            match settle_fuel_boundary(&mut ctx, remaining, FuelBoundary::Slice) {
                FuelDecision::Grant(grant) => install_fuel_slice(&mut ctx, grant)?,
                FuelDecision::Exhausted => return Err(exhausted_fuel(&mut ctx, None)),
                FuelDecision::Suspend => wasmtime::bail!("new epoch has no fuel allowance"),
            }
        }
        Ok(wasmtime::UpdateDeadline::Continue(1))
    });
}

/// A native P3 program supplied as bytes or compiled for the builder's engine.
pub enum Program {
    Bytes(Vec<u8>),
    Precompiled(Arc<Component>),
    ValidatedKernel(Arc<ValidatedKernel>),
}

/// Builder for constructing one Cell's host-side process representation.
///
/// Use [`Builder::ordinary`] for an ordinary child with a private root. Use
/// [`Builder::kernel`] for a kernel Cell with an authoritative `CidTree` root
/// and the private readiness import. Both modes install one capability-granted
/// `wetware:transport` endpoint.
pub struct Builder {
    env: Vec<String>,
    args: Vec<String>,
    wasm_debug: bool,
    program: Program,
    runtime_engine: Option<crate::engine::RuntimeEngine>,
    stdin: BoxAsyncRead,
    stdout: BoxAsyncWrite,
    stderr: BoxAsyncWrite,
    granted_transport: crate::p3::GrantedTransport,
    cache_mode: Option<cache::CacheMode>,
    mode: ConstructionMode,
    fuel_scheduler: FuelScheduler,
    fuel_observer: Option<FuelObserver>,
    filesystem_resources: Arc<cache::CellResources>,
    filesystem_scope: cache::FsScope,
    filesystem_owner: cache::FsOwner,
    filesystem_finalizer: Option<cache::FsFinalizer>,
    filesystem_completion: cache::FsCompletion,
    #[cfg(test)]
    fail_after_filesystem_setup: bool,
}

/// Handle for the host side of the capability-granted transport.
pub struct DataStreamHandles {
    host_transport: Option<crate::p3::HostTransport>,
}

impl DataStreamHandles {
    pub fn take_host_stream(&mut self) -> Option<crate::p3::HostTransport> {
        self.host_transport.take()
    }

    pub fn take_host_split(
        &mut self,
    ) -> Option<(
        tokio::io::ReadHalf<crate::p3::HostTransport>,
        tokio::io::WriteHalf<crate::p3::HostTransport>,
    )> {
        self.host_transport.take().map(tokio::io::split)
    }
}

impl Builder {
    /// Construct an ordinary Cell with a private empty root.
    pub fn ordinary<R, W1, W2>(
        program: Program,
        stdin: R,
        stdout: W1,
        stderr: W2,
        filesystem: FilesystemOwnership,
    ) -> (Self, DataStreamHandles)
    where
        R: AsyncRead + Send + Sync + Unpin + 'static,
        W1: AsyncWrite + Send + Sync + Unpin + 'static,
        W2: AsyncWrite + Send + Sync + Unpin + 'static,
    {
        Self::new(
            program,
            stdin,
            stdout,
            stderr,
            filesystem,
            ConstructionMode::Ordinary,
        )
    }

    /// Construct a kernel Cell with an authoritative root and readiness import.
    pub fn kernel<R, W1, W2>(
        program: Program,
        stdin: R,
        stdout: W1,
        stderr: W2,
        root: Arc<crate::vfs::CidTree>,
        readiness_gate: Arc<authority::KernelReadyGate>,
        filesystem: FilesystemOwnership,
    ) -> (Self, DataStreamHandles)
    where
        R: AsyncRead + Send + Sync + Unpin + 'static,
        W1: AsyncWrite + Send + Sync + Unpin + 'static,
        W2: AsyncWrite + Send + Sync + Unpin + 'static,
    {
        Self::new(
            program,
            stdin,
            stdout,
            stderr,
            filesystem,
            ConstructionMode::Kernel {
                root,
                readiness_gate,
            },
        )
    }

    fn new<R, W1, W2>(
        program: Program,
        stdin: R,
        stdout: W1,
        stderr: W2,
        filesystem: FilesystemOwnership,
        mode: ConstructionMode,
    ) -> (Self, DataStreamHandles)
    where
        R: AsyncRead + Send + Sync + Unpin + 'static,
        W1: AsyncWrite + Send + Sync + Unpin + 'static,
        W2: AsyncWrite + Send + Sync + Unpin + 'static,
    {
        let (host_transport, granted_transport) = crate::p3::HostTransport::bounded_pair();
        let handles = DataStreamHandles {
            host_transport: Some(host_transport),
        };
        let (
            filesystem_resources,
            filesystem_scope,
            filesystem_owner,
            filesystem_finalizer,
            filesystem_completion,
        ) = filesystem.into_parts();
        let builder = Self {
            env: Vec::new(),
            args: Vec::new(),
            wasm_debug: false,
            program,
            runtime_engine: None,
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            granted_transport,
            cache_mode: None,
            mode,
            fuel_scheduler: FuelScheduler::new(INITIAL_FUEL),
            fuel_observer: None,
            filesystem_resources,
            filesystem_scope,
            filesystem_owner,
            filesystem_finalizer: Some(filesystem_finalizer),
            filesystem_completion,
            #[cfg(test)]
            fail_after_filesystem_setup: false,
        };
        (builder, handles)
    }

    /// Set WASM debug mode
    pub fn with_wasm_debug(mut self, debug: bool) -> Self {
        self.wasm_debug = debug;
        self
    }

    /// Add environment variables
    pub fn with_env(mut self, env: Vec<String>) -> Self {
        self.env = env;
        self
    }

    /// Add command line arguments
    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    /// Provide the paired Wasmtime engine and epoch clock for this process.
    pub fn with_runtime_engine(mut self, runtime_engine: crate::engine::RuntimeEngine) -> Self {
        self.runtime_engine = Some(runtime_engine);
        self
    }

    /// Set the cache mode for this process.
    ///
    /// - `CacheMode::Shared`: shares a global pinset cache (efficient, default for trusted procs)
    /// - `CacheMode::Isolated`: private pinset, no shared state (for untrusted guests)
    pub fn with_cache(mut self, mode: cache::CacheMode) -> Self {
        self.cache_mode = Some(mode);
        self
    }

    /// Set the fuel scheduler for the new Store. `Executor.spawn` uses this
    /// method to apply the authority specified by a one-shot `FuelPolicy`.
    pub fn with_fuel_scheduler(mut self, scheduler: FuelScheduler) -> Self {
        self.fuel_scheduler = scheduler;
        self
    }

    /// Previous name for [`Self::with_fuel_scheduler`].
    #[deprecated(note = "use with_fuel_scheduler")]
    pub fn with_fuel_estimator(self, scheduler: FuelScheduler) -> Self {
        self.with_fuel_scheduler(scheduler)
    }

    /// Install opt-in observation of production fuel decisions and epoch openings.
    #[doc(hidden)]
    pub fn with_fuel_observer(mut self, observer: FuelObserver) -> Self {
        self.fuel_observer = Some(observer);
        self
    }

    #[cfg(feature = "test-support")]
    pub fn with_filesystem_test_hook(
        self,
        hook: Arc<dyn Fn(cache::FsTestEvent) + Send + Sync>,
    ) -> Self {
        self.filesystem_scope.set_test_hook(hook);
        self
    }

    pub fn filesystem_completion(&self) -> cache::FsCompletion {
        self.filesystem_completion.clone()
    }

    pub fn take_filesystem_finalizer(&mut self) -> Option<cache::FsFinalizer> {
        self.filesystem_finalizer.take()
    }

    #[cfg(test)]
    fn fail_after_filesystem_setup(mut self) -> Self {
        self.fail_after_filesystem_setup = true;
        self
    }

    /// Build the host-side process representation.
    pub async fn build(mut self) -> Result<Proc> {
        if let Some(finalizer) = self.filesystem_finalizer.take() {
            tokio::spawn(async move {
                let _ = finalizer.run().await;
            });
        }
        Proc::new(ProcInit {
            env: self.env,
            args: self.args,
            program: self.program,
            runtime_engine: self.runtime_engine,
            stdin: self.stdin,
            stdout: self.stdout,
            stderr: self.stderr,
            granted_transport: self.granted_transport,
            cache_mode: self.cache_mode,
            mode: self.mode,
            fuel_scheduler: self.fuel_scheduler,
            fuel_observer: self.fuel_observer,
            filesystem_resources: self.filesystem_resources,
            filesystem_scope: self.filesystem_scope,
            filesystem_owner: self.filesystem_owner,
            #[cfg(test)]
            fail_after_filesystem_setup: self.fail_after_filesystem_setup,
        })
        .await
    }
}

/// Prepared Cell process and its runtime configuration.
///
/// `Builder::build` compiles, links, and validates the component without
/// executable instantiation or physical fuel. `Proc::run` applies the initial
/// fuel decision before `instantiate_async` can execute guest start functions.
/// Start functions use the same hooks and settlement path as `wasi:cli/run`.
pub struct Proc {
    /// The first poll consumes the prepared command and its single admission.
    pre: Option<WasiCliCommandPre<ComponentRunStates>>,
    store: Store<ComponentRunStates>,
    terminal_fuel: Option<TerminalFuel>,
}

/// The inner future holds a shorter borrow and drops before this owner.
struct AdmittedProc<'a>(&'a mut Proc);

/// Only a single raw Wasm activation over the entire invocation can qualify.
/// Multiple or overlapping activations require stronger outcome attribution.
#[derive(Clone, Copy, Eq, PartialEq)]
enum WasmActivation {
    Fresh,
    Inside,
    Returned,
    Ineligible,
}

impl AdmittedProc<'_> {
    fn retire(&mut self) {
        if self.0.terminal_fuel.is_some() {
            return;
        }
        let store = &mut self.0.store;
        let remaining = store.get_fuel().ok();
        let state = store.data_mut();
        let disposition = state.retire_terminal_fuel(remaining);
        self.0.terminal_fuel = Some(disposition);
        state.fuel_metrics.flush();
        tracing::debug!(?disposition, "fuel.terminal");
    }
}

impl Drop for AdmittedProc<'_> {
    fn drop(&mut self) {
        self.retire();
        // The consumed admission leaves no future boundary to answer requests.
        self.0.store.data_mut().late_inspection.take();
        self.0.store.data_mut().fuel_inspector.take();
    }
}

impl ComponentRunStates {
    fn accept_fuel_selection(&mut self) {
        let Some(late) = &mut self.late_inspection else {
            return;
        };
        if late.changed_since_last_boundary() {
            self.fuel_inspector = late.take();
            if let Some(owner) = &mut self.fuel_inspector {
                if self.fuel_scheduler.live_slice.is_some() {
                    owner.state = crate::fuel_inspector::FuelState::Running;
                }
            }
        }
        if self
            .fuel_inspector
            .as_ref()
            .is_some_and(|owner| owner.detached())
        {
            self.fuel_inspector = None;
        }
    }

    fn retire_terminal_fuel(&mut self, remaining: Option<u64>) -> TerminalFuel {
        self.accept_fuel_selection();
        let Some(slice) = self.fuel_scheduler.live_slice else {
            return TerminalFuel::NoLiveGrant;
        };
        let Some(remaining) = remaining.filter(|fuel| *fuel <= slice.physical()) else {
            self.fuel_scheduler.live_slice.take();
            return TerminalFuel::Unavailable;
        };
        let consumed = slice.consumed(remaining);
        if let Some((boundary, _)) = self
            .terminal_sample
            .take()
            .filter(|(_, fuel)| remaining > 0 && *fuel == remaining)
        {
            retire_fuel(self, remaining, boundary);
            return TerminalFuel::Exact(consumed);
        }
        // Cancellation, unwind and a P3 result alone supply no spill witness.
        self.fuel_scheduler.live_slice.take();
        self.fuel_scheduler.debit(consumed);
        TerminalFuel::LowerBound(consumed)
    }
}

impl Proc {
    /// Create a new WASM process with explicit stdio handles provided by the host.
    async fn new(init: ProcInit) -> Result<Self> {
        let ProcInit {
            env,
            args,
            program,
            runtime_engine,
            stdin,
            stdout,
            stderr,
            granted_transport,
            cache_mode,
            mode,
            fuel_scheduler,
            fuel_observer,
            filesystem_resources,
            filesystem_scope,
            filesystem_owner,
            #[cfg(test)]
            fail_after_filesystem_setup,
        } = init;
        if let Program::Bytes(bytes) = &program {
            check_component_size(bytes)?;
        }
        let cache_mode = cache_mode.map(Arc::new);
        let (cid_tree, kernel_ready_gate) = match mode {
            ConstructionMode::Ordinary => (None, None),
            ConstructionMode::Kernel {
                root,
                readiness_gate,
            } => (Some(root), Some(readiness_gate)),
        };
        let stdin_stream = AsyncStdinStream::new(stdin);
        let stdout_stream = FlushGatedStdoutStream::new(stdout);
        let stderr_stream = FlushGatedStdoutStream::new(stderr);

        let runtime_engine = runtime_engine.ok_or_else(|| {
            anyhow!("Cell Builder requires a paired runtime Engine and epoch clock")
        })?;
        let engine = runtime_engine.engine();
        let epoch_clock = runtime_engine.subscribe();
        let opened_epoch = epoch_clock.current_epoch();
        let kernel = kernel_ready_gate.is_some();
        if let Program::ValidatedKernel(validated) = &program {
            anyhow::ensure!(
                kernel,
                "a validated kernel requires kernel construction mode"
            );
            anyhow::ensure!(
                wasmtime::Engine::same(&engine, &validated.engine),
                "validated kernel belongs to a different runtime engine"
            );
        }

        // Prepare environment variables as key-value pairs
        let envs: Vec<(&str, &str)> = env.iter().filter_map(|var| var.split_once('=')).collect();

        // Wire the guest to inherit the host stdio handles.
        let mut wasi_builder = WasiCtxBuilder::new();
        wasi_builder
            .stdin(stdin_stream)
            .stdout(stdout_stream)
            .stderr(stderr_stream)
            .envs(&envs)
            .args(&args);

        // One Cell+Host logical charge and one foreground producer cover the
        // serial private-directory/preopen setup. Cleanup authorization is
        // admitted before each private effect and retains the same root/F.
        let setup = filesystem_resources.host().try_cleanup_transaction(
            filesystem_resources.try_logical_io()?,
            &[&filesystem_scope],
        )?;

        // Anchor the guest's WASI filesystem at `/` so wasi-libc has a
        // starting descriptor for absolute-path resolution. The preopened
        // path is `CidTree::staging_dir()` purely as a protocol anchor:
        // `fs_intercept` overrides every open/readdir/stat call before
        // it reads from this directory and routes through
        // descriptor-relative `CidTree::resolve_at_in`. The preopen's actual
        // on-disk contents are dir-listing stubs populated lazily by
        // `fs_intercept`, not the guest's view. See doc/capabilities.md.
        fn assert_send<T: Send>(_: &T) {}
        assert_send(&wasi_builder);
        let cid_tree_staging = cid_tree.as_ref().map(|tree| tree.staging_dir().to_owned());
        let setup_scope = filesystem_scope.clone();
        let setup_resources = Arc::clone(&filesystem_resources);
        let setup_context = setup.continuation();
        let filesystem = setup
            .run_process_setup(&filesystem_scope, move || {
                configure_process_filesystem(
                    wasi_builder,
                    cid_tree_staging,
                    setup_resources,
                    setup_scope,
                    setup_context,
                )
            })
            .await?;

        #[cfg(test)]
        if fail_after_filesystem_setup {
            return Err(anyhow!("injected failure after process filesystem setup"));
        }

        let state = filesystem.install(|filesystem| ComponentRunStates {
            wasi_ctx: filesystem.wasi,
            resource_table: ResourceTable::new(),
            granted_transport,
            cache_mode,
            filesystem_scope,
            filesystem_resources,
            _filesystem_owner: filesystem_owner,
            cid_tree,
            fs_descriptors: crate::fs_intercept::DescriptorContexts::default(),
            fuel_scheduler,
            fuel_metrics: runtime_engine.fuel_metrics().writer(),
            terminal_sample: None,
            epoch_clock,
            opened_epoch,
            fuel_observer,
            fuel_inspector: None,
            late_inspection: None,
            wasi_exit: false,
            process_polls: Arc::default(),
            calling_host_poll: 0,
            activation: WasmActivation::Fresh,
            kernel_startup: KernelStartup::Initializing,
            kernel_ready_gate,
        });

        drop(setup);

        #[cfg(test)]
        state.filesystem_scope.test_event(
            cache::FilesystemOperation::ProcessSetup,
            cache::FsTestStage::Published,
            None,
        );

        // Instantiate it as a normal component. The canonical engine has
        // Wasmtime's optional persistent cache configured, so this path stays
        // portable while reusing host-local compiled code when available.
        let pre = match program {
            Program::ValidatedKernel(validated) => validated.pre.clone(),
            program => {
                let component = match program {
                    Program::Precompiled(component) => {
                        tracing::debug!("Using precompiled guest component");
                        component
                    }
                    Program::Bytes(bytecode) => {
                        let start = std::time::Instant::now();
                        let compiled = crate::engine::compile_component(&engine, &bytecode)?;
                        tracing::debug!(
                            elapsed_ms = start.elapsed().as_millis(),
                            "Guest component ready"
                        );
                        Arc::new(compiled)
                    }
                    Program::ValidatedKernel(_) => unreachable!("validated kernel handled above"),
                };
                let component_type = component.component_type();
                tracing::trace!(
                    imports = component_type.imports(&engine).len(),
                    exports = component_type.exports(&engine).len(),
                    "Guest component type summary"
                );
                for (name, item) in component_type.imports(&engine) {
                    tracing::trace!(name, item = ?item, "Guest component import");
                }
                for (name, item) in component_type.exports(&engine) {
                    tracing::trace!(name, item = ?item, "Guest component export");
                }

                let pre_start = std::time::Instant::now();
                let linker =
                    production_linker(&engine, kernel, kernel || state.cache_mode.is_some())?;
                let pre = validate_command(&component, &linker, kernel)?;
                tracing::trace!(
                    elapsed_ms = pre_start.elapsed().as_millis(),
                    "Guest component pre-instantiated"
                );
                pre
            }
        };

        let mut store = Store::new(&engine, state);

        // Settle the prior installation in the synchronized epoch callback.
        install_epoch_fuel_callback(&mut store);
        store.set_epoch_deadline(1);

        install_fuel_hooks(&mut store);

        Ok(Self {
            pre: Some(pre),
            store,
            terminal_fuel: None,
        })
    }

    /// Instantiate the prepared guest and invoke `wasi:cli/run#run`.
    pub async fn run(mut self) -> Result<()> {
        self.run_borrowed().await
    }

    /// Run while the caller retains the Store, so its lifecycle owner can close
    /// native effect admission before releasing guest resources on every exit.
    /// Polling either borrowed run method consumes this Proc's single admission.
    pub async fn run_borrowed(&mut self) -> Result<()> {
        self.run_with_initialization(|| {}).await
    }

    /// Return the WASI command status, including explicit `exit-with-code` calls.
    /// Call `initialized` after instantiation and before entering `wasi:cli/run`.
    pub async fn run_status_borrowed(&mut self, initialized: impl FnOnce()) -> Result<i32> {
        match self.run_with_initialization(initialized).await {
            Ok(()) => Ok(0),
            Err(error) => match error.downcast_ref::<wasmtime_wasi::I32Exit>() {
                Some(exit) => Ok(exit.0),
                None => Err(error),
            },
        }
    }

    async fn run_with_initialization(&mut self, initialized: impl FnOnce()) -> Result<()> {
        let pre = self
            .pre
            .take()
            .ok_or_else(|| anyhow!("Cell process already admitted"))?;
        let mut owner = AdmittedProc(self);
        let result = {
            let proc = &mut *owner.0;
            let sequence = Arc::clone(&proc.store.data().process_polls);
            let mut run = std::pin::pin!(proc.run_admitted(pre, initialized));
            std::future::poll_fn(|cx| {
                sequence.fetch_add(1, Ordering::Relaxed);
                run.as_mut().poll(cx)
            })
            .await
        };
        result?;
        owner.retire();
        let proc = &mut *owner.0;
        if proc.store.data().fuel_scheduler.current_decision() == FuelDecision::Exhausted {
            return Err(
                exhausted_fuel(&mut proc.store.as_context_mut(), proc.terminal_fuel).into(),
            );
        }
        Ok(())
    }

    /// Read the final installation's disposition after the invocation ends.
    pub fn terminal_fuel(&self) -> Option<TerminalFuel> {
        self.terminal_fuel
    }

    /// Enable bounded, read-only fuel inspection for this Store incarnation.
    ///
    /// The trusted embedder must retain this handle; it is never exposed to
    /// guest code. Requests can time out while no safe fuel boundary occurs.
    /// Enrollment is single-use and must precede `run`.
    pub fn fuel_inspector(&mut self) -> Result<crate::fuel_inspector::FuelInspector> {
        anyhow::ensure!(
            self.store.data().fuel_inspector.is_none()
                && self.store.data().late_inspection.is_none(),
            "fuel inspector already attached"
        );
        anyhow::ensure!(self.pre.is_some(), "Cell process already admitted");
        let (owner, inspector) = crate::fuel_inspector::Owner::new();
        self.store.data_mut().fuel_inspector = Some(Box::new(owner));
        Ok(inspector)
    }

    /// Prepare a dormant, bounded route to this Store. A late selection
    /// starts collecting decisions only when the owner accepts the request.
    pub fn late_fuel_inspector(&mut self) -> Result<crate::fuel_inspector::LateFuelInspector> {
        anyhow::ensure!(self.pre.is_some(), "Cell process already admitted");
        let state = self.store.data_mut();
        anyhow::ensure!(
            state.fuel_inspector.is_none() && state.late_inspection.is_none(),
            "fuel inspector already attached"
        );
        let (owner, handle) = crate::fuel_inspector::LateFuelInspector::new();
        state.late_inspection = Some(owner);
        Ok(handle)
    }

    async fn run_admitted(
        &mut self,
        pre: WasiCliCommandPre<ComponentRunStates>,
        initialized: impl FnOnce(),
    ) -> Result<()> {
        if self.store.data().kernel_ready_gate.is_none() {
            return self.run_command(pre, initialized, None).await;
        }
        let deadline = tokio::time::Instant::now() + KERNEL_STARTUP_TIMEOUT;
        let (committed, mut ready) = tokio::sync::oneshot::channel();
        let startup = PendingKernelReady {
            deadline,
            committed,
        };
        let mut run = std::pin::pin!(self.run_command(pre, initialized, Some(startup)));
        tokio::select! {
            biased;
            Ok(()) = &mut ready => run.await,
            _ = tokio::time::sleep_until(deadline) => Err(STARTUP_TIMEOUT.into()),
            result = &mut run => {
                // A guest can commit or exit in the same poll that crosses the deadline.
                if tokio::time::Instant::now() >= deadline && ready.try_recv().is_err() {
                    return Err(STARTUP_TIMEOUT.into());
                }
                result
            },
        }
    }

    async fn run_command(
        &mut self,
        pre: WasiCliCommandPre<ComponentRunStates>,
        initialized: impl FnOnce(),
        startup: Option<PendingKernelReady>,
    ) -> Result<()> {
        if self.store.data_mut().open_latest_epoch().is_some() {
            self.store.set_epoch_deadline(1);
        }
        self.store.data_mut().accept_fuel_selection();
        let decision = self.store.data().fuel_scheduler.current_decision();
        apply_fuel_decision(&mut self.store.as_context_mut(), decision).await?;
        if let FuelDecision::Grant(grant) = decision {
            tracing::trace!(grant, "fuel.initial");
        }

        let start = std::time::Instant::now();
        let (command, initialize) =
            match tokio::time::timeout(std::time::Duration::from_secs(5), async {
                if startup.is_none() {
                    return Ok((pre.instantiate_async(&mut self.store).await?, None));
                }
                let instance = pre
                    .instance_pre()
                    .instantiate_async(&mut self.store)
                    .await?;
                let command = WasiCliCommand::new(&mut self.store, &instance)?;
                let boot = instance
                    .get_export_index(&mut self.store, None, KERNEL_BOOT)
                    .expect("validated PID0 boot interface");
                let index = instance
                    .get_export_index(&mut self.store, Some(&boot), "initialize")
                    .expect("validated PID0 initialize");
                let initialize = instance
                    .get_typed_func::<(), (std::result::Result<(), ()>,)>(&mut self.store, index)?;
                Ok::<_, wasmtime::Error>((command, Some(initialize)))
            })
            .await
            {
                Ok(result) => {
                    crate::engine::record_instantiation(
                        if result.is_ok() {
                            crate::lifecycle::Outcome::Success
                        } else {
                            crate::lifecycle::Outcome::Error
                        },
                        start.elapsed(),
                    );
                    result?
                }
                Err(_) => {
                    crate::engine::record_instantiation(
                        crate::lifecycle::Outcome::Timeout,
                        start.elapsed(),
                    );
                    tracing::error!(
                        event_code = 300u16,
                        timeout_ms = 5_000u64,
                        elapsed_ms = start.elapsed().as_millis(),
                        "Guest component instantiation timed out"
                    );
                    return Err(anyhow!("guest component instantiation timed out"));
                }
            };
        tracing::trace!(
            elapsed_ms = start.elapsed().as_millis(),
            "Guest component instantiated"
        );

        let remaining = self.store.get_fuel()?;
        if self
            .store
            .data()
            .fuel_scheduler
            .live_slice
            .is_some_and(|slice| slice.consumed(remaining) > 0)
        {
            let mut ctx = self.store.as_context_mut();
            settle_and_apply_fuel_boundary(&mut ctx, remaining, FuelBoundary::Slice).await?;
        }

        if let (Some(initialize), Some(startup)) = (initialize, startup) {
            let (status,) = initialize
                .call_async(&mut self.store, ())
                .await
                .map_err(|error| {
                    let reason = if error.downcast_ref::<wasmtime_wasi::I32Exit>().is_some() {
                        "PID0 #initialize exited early"
                    } else if error.downcast_ref::<wasmtime::Trap>().is_some() {
                        "PID0 #initialize trapped"
                    } else {
                        "PID0 #initialize invocation failed"
                    };
                    anyhow::Error::from(error).context(KernelStartupFailure(reason))
                })?;
            status.map_err(|()| KernelStartupFailure("PID0 #initialize returned err"))?;
            anyhow::ensure!(
                tokio::time::Instant::now() < startup.deadline,
                STARTUP_TIMEOUT
            );
            self.store.data_mut().kernel_startup = KernelStartup::AwaitingReady(startup);
        }
        initialized();
        // Direct Proc callers retain the full diagnostic and its typed cause.
        let command_error = |context: &str, error: wasmtime::Error| {
            let message = format!("{context}: {error:#}");
            anyhow::Error::from(error).context(message)
        };
        let call = self
            .store
            .run_concurrent(async move |access| command.wasi_cli_run().call_run(access).await)
            .await
            .map_err(|error| command_error("P3 command event loop failed", error))
            .and_then(|call| {
                call.map_err(|error| command_error("failed to call `wasi:cli/run`", error))
            });
        let awaiting_ready = matches!(
            &self.store.data().kernel_startup,
            KernelStartup::AwaitingReady(_)
        );
        let result = call.map_err(|error| {
            if awaiting_ready {
                let reason = if error.downcast_ref::<wasmtime_wasi::I32Exit>().is_some() {
                    "kernel exited before kernel_ready"
                } else if error.downcast_ref::<wasmtime::Trap>().is_some() {
                    "kernel trapped before kernel_ready"
                } else {
                    "kernel command invocation failed before kernel_ready"
                };
                error.context(KernelStartupFailure(reason))
            } else {
                error
            }
        })?;
        // Both the component driver and typed call succeeded. A sole completed
        // raw entry returned normally and spilled its fuel. A WIT error is a
        // returned value too. Future drop and a selected trap never reach here.
        if self.store.data().activation == WasmActivation::Returned {
            self.store.data_mut().terminal_sample = self
                .store
                .get_fuel()
                .ok()
                .map(|fuel| (FuelBoundary::Slice, fuel));
        }
        if awaiting_ready {
            let reason = match result {
                Ok(()) => "kernel exited before kernel_ready",
                Err(()) => "kernel policy setup or command failed before kernel_ready",
            };
            return Err(KernelStartupFailure(reason).into());
        }
        result.map_err(|()| anyhow!("guest returned non-zero exit status"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;

    struct PendingFlushWriter {
        bytes: Arc<std::sync::Mutex<Vec<u8>>>,
        flush_open: Arc<AtomicBool>,
        flush_waker: Arc<std::sync::Mutex<Option<std::task::Waker>>>,
    }

    struct FailingTransportReader;

    impl AsyncRead for FailingTransportReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buffer: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "injected transport read failure",
            )))
        }
    }

    struct FailingTransportWriter;

    struct PollCounter<F> {
        future: Pin<Box<F>>,
        polls: Arc<AtomicUsize>,
    }

    impl<F: Future> Future for PollCounter<F> {
        type Output = F::Output;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            self.polls.fetch_add(1, Ordering::Relaxed);
            self.future.as_mut().poll(cx)
        }
    }

    impl AsyncWrite for FailingTransportWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _bytes: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected transport write failure",
            )))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected transport flush failure",
            )))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for PendingFlushWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.bytes
                .lock()
                .expect("pending-flush byte lock")
                .extend_from_slice(bytes);
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            if self.flush_open.load(Ordering::Acquire) {
                Poll::Ready(Ok(()))
            } else {
                *self.flush_waker.lock().expect("pending-flush waker lock") =
                    Some(cx.waker().clone());
                Poll::Pending
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.poll_flush(cx)
        }
    }

    const ROUTING_KEY_PROBE_COMPONENT: &str = r#"
        (component
          (type $key-type
            (instance
              (type $derive-type
                (func (param "data" (list u8)) (result string)))
              (export "derive" (func (type $derive-type)))))
          (import "wetware:routing/key@0.1.0"
            (instance $key (type $key-type)))
          (alias export $key "derive" (func $derive))

          (core module $libc
            (memory (export "memory") 1)
            (global $last (mut i32) (i32.const 4096))
            (func $realloc (export "realloc")
              (param $old-ptr i32)
              (param $old-size i32)
              (param $align i32)
              (param $new-size i32)
              (result i32)
              (local $ret i32)

              local.get $old-ptr
              if unreachable end

              (global.set $last
                (i32.and
                  (i32.add
                    (global.get $last)
                    (i32.add (local.get $align) (i32.const -1)))
                  (i32.xor
                    (i32.add (local.get $align) (i32.const -1))
                    (i32.const -1))))
              global.get $last
              local.set $ret
              (global.set $last
                (i32.add (global.get $last) (local.get $new-size)))
              local.get $ret))
          (core instance $libc (instantiate $libc))

          (core func $derive-lowered
            (canon lower (func $derive)
              (memory $libc "memory")
              (realloc (func $libc "realloc"))))

          (core module $probe
            (import "libc" "memory" (memory 1))
            (import "" "derive" (func $derive (param i32 i32 i32)))
            (data (i32.const 0) "ww.chess.v1")
            (func (export "probe") (result i32)
              i32.const 0
              i32.const 11
              i32.const 96
              call $derive
              i32.const 96))
          (core instance $probe
            (instantiate $probe
              (with "libc" (instance $libc))
              (with "" (instance
                (export "derive" (func $derive-lowered))))))

          (func (export "probe") (result string)
            (canon lift (core func $probe "probe")
              (memory $libc "memory")
              (realloc (func $libc "realloc")))))
    "#;

    const P3_NOOP_COMMAND: &str = r#"
        (component
          (core func $task-return (canon task.return (result (result))))
          (core module $noop
            (import "" "task-return" (func $task-return (param i32)))
            (func (export "run")
              i32.const 0
              call $task-return))
          (core instance $instance
            (instantiate $noop
              (with "" (instance
                (export "task-return" (func $task-return))))))
          (func $run async (result (result))
            (canon lift (core func $instance "run") async))
          (instance (export (interface "wasi:cli/run@0.3.0"))
            (export "run" (func $run))))
    "#;

    const P3_TRAPPING_START_COMMAND: &str = r#"
        (component
          (core func $task-return (canon task.return (result (result))))
          (core module $command
            (import "" "task-return" (func $task-return (param i32)))
            (func $start
              unreachable)
            (start $start)
            (func (export "run")
              i32.const 0
              call $task-return))
          (core instance $instance
            (instantiate $command
              (with "" (instance
                (export "task-return" (func $task-return))))))
          (func $run async (result (result))
            (canon lift (core func $instance "run") async))
          (instance (export (interface "wasi:cli/run@0.3.0"))
            (export "run" (func $run))))
    "#;

    const P3_COUNTED_START_COMMAND: &str =
        include_str!("../../../tests/fixtures/counted-start-component.wat");

    struct EpochTicker {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl EpochTicker {
        fn start(engine: Arc<Engine>) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::sched::EPOCH_TICK_MS,
                    ));
                    if !thread_stop.load(Ordering::Acquire) {
                        engine.increment_epoch();
                    }
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for EpochTicker {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                thread.join().expect("epoch ticker thread");
            }
        }
    }

    #[tokio::test]
    async fn p3_stdio_flush_waits_for_the_underlying_host_writer() {
        use tokio::io::AsyncWriteExt;

        let bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flush_open = Arc::new(AtomicBool::new(false));
        let flush_waker = Arc::new(std::sync::Mutex::new(None));
        let stdout = FlushGatedStdoutStream::new(Box::new(PendingFlushWriter {
            bytes: bytes.clone(),
            flush_open: flush_open.clone(),
            flush_waker: flush_waker.clone(),
        }));
        let mut writer = Box::into_pin(stdout.async_stream());

        writer.as_mut().write_all(b"final response").await.unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                writer.as_mut().flush()
            )
            .await
            .is_err(),
            "P3 stdio flush completed before the host writer"
        );

        flush_open.store(true, Ordering::Release);
        flush_waker
            .lock()
            .expect("pending-flush waker lock")
            .take()
            .expect("pending flush registered no waker")
            .wake();
        writer.as_mut().flush().await.unwrap();
        assert_eq!(
            bytes.lock().expect("pending-flush byte lock").as_slice(),
            b"final response"
        );
    }

    fn component_test_state_with_fuel(
        fuel_scheduler: FuelScheduler,
        fuel_observer: Option<FuelObserver>,
    ) -> ComponentRunStates {
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component test runtime engine");
        component_test_state_with_runtime(fuel_scheduler, fuel_observer, &runtime_engine)
    }

    fn component_test_state_with_runtime(
        fuel_scheduler: FuelScheduler,
        fuel_observer: Option<FuelObserver>,
        runtime_engine: &crate::engine::RuntimeEngine,
    ) -> ComponentRunStates {
        let (_host, granted_transport) = crate::p3::HostTransport::bounded_pair();
        let (
            filesystem_resources,
            filesystem_scope,
            filesystem_owner,
            filesystem_finalizer,
            _completion,
        ) = FilesystemOwnership::test().into_parts();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = filesystem_finalizer.run().await;
            });
        } else {
            // Synchronous fuel-accounting tests never create filesystem work.
            // Dropping the finalizer exercises its fail-closed fallback without
            // requiring those otherwise synchronous tests to own a runtime.
            drop(filesystem_finalizer);
        }
        let epoch_clock = runtime_engine.subscribe();
        let opened_epoch = epoch_clock.current_epoch();
        ComponentRunStates {
            wasi_ctx: WasiCtxBuilder::new().build(),
            resource_table: ResourceTable::new(),
            granted_transport,
            cache_mode: None,
            filesystem_scope,
            filesystem_resources,
            _filesystem_owner: filesystem_owner,
            cid_tree: None,
            fs_descriptors: crate::fs_intercept::DescriptorContexts::default(),
            fuel_scheduler,
            fuel_metrics: runtime_engine.fuel_metrics().writer(),
            terminal_sample: None,
            epoch_clock,
            opened_epoch,
            fuel_observer,
            fuel_inspector: None,
            late_inspection: None,
            wasi_exit: false,
            process_polls: Arc::default(),
            calling_host_poll: 0,
            activation: WasmActivation::Fresh,
            kernel_startup: KernelStartup::Initializing,
            kernel_ready_gate: None,
        }
    }

    async fn linked_routing_key_probe_bytes_with_fuel(
        bytes: &[u8],
        fuel_scheduler: FuelScheduler,
        fuel_observer: Option<FuelObserver>,
    ) -> (
        Store<ComponentRunStates>,
        wasmtime::component::TypedFunc<(), (String,)>,
        crate::engine::EpochPublisher,
    ) {
        let (runtime_engine, publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let component = Component::new(&engine, bytes).expect("routing-key probe component");
        let mut linker = Linker::new(&engine);
        add_p3_wasi_to_linker(&mut linker).expect("install P3 WASI imports");
        add_routing_key_to_linker(&mut linker).expect("install routing-key import");
        let initial_decision = fuel_scheduler.current_decision();
        let mut store = Store::new(
            &engine,
            component_test_state_with_runtime(fuel_scheduler, fuel_observer, &runtime_engine),
        );
        match initial_decision {
            FuelDecision::Grant(grant) => install_fuel_slice(&mut store.as_context_mut(), grant)
                .expect("routing-key test fuel"),
            FuelDecision::Exhausted => {
                store
                    .fuel_async_yield_interval(Some(YIELD_INTERVAL))
                    .expect("routing-key yield interval");
                store
                    .set_fuel(YIELD_RESERVE)
                    .expect("routing-key exhausted reserve");
            }
            FuelDecision::Suspend => unreachable!("new test epoch has authority"),
        }
        store.set_epoch_deadline(1);
        install_epoch_fuel_callback(&mut store);
        install_fuel_hooks(&mut store);
        let instance = linker
            .instantiate_async(&mut store, &component)
            .await
            .expect("instantiate routing-key probe");
        let probe = instance
            .get_typed_func::<(), (String,)>(&mut store, "probe")
            .expect("typed routing-key probe export");
        (store, probe, publisher)
    }

    async fn linked_routing_key_probe_bytes(
        bytes: &[u8],
    ) -> (
        Store<ComponentRunStates>,
        wasmtime::component::TypedFunc<(), (String,)>,
        crate::engine::EpochPublisher,
    ) {
        linked_routing_key_probe_bytes_with_fuel(bytes, FuelScheduler::new(INITIAL_FUEL), None)
            .await
    }

    async fn linked_routing_key_probe() -> (
        Store<ComponentRunStates>,
        wasmtime::component::TypedFunc<(), (String,)>,
        crate::engine::EpochPublisher,
    ) {
        linked_routing_key_probe_bytes(ROUTING_KEY_PROBE_COMPONENT.as_bytes()).await
    }

    fn compiled_routing_key_probe_bytes() -> Vec<u8> {
        static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        BYTES
            .get_or_init(|| {
                let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
                let artifact = root
                    .join("target/routing-key-probe/wasm32-wasip3/release/routing_key_probe.wasm");
                if !artifact.is_file() {
                    let status = std::process::Command::new("make")
                        .current_dir(&root)
                        .arg("routing-key-probe")
                        .status()
                        .expect("launch routing-key-probe build");
                    assert!(status.success(), "routing-key-probe build failed");
                }
                std::fs::read(&artifact)
                    .unwrap_or_else(|error| panic!("read {}: {error}", artifact.display()))
            })
            .clone()
    }

    #[tokio::test]
    async fn routing_key_wit_call_matches_golden_vector_and_is_deterministic() {
        let (mut store, probe, _publisher) = linked_routing_key_probe().await;

        for _ in 0..2 {
            let (key,) = probe
                .call_async(&mut store, ())
                .await
                .expect("call routing-key probe");
            assert_eq!(
                key,
                "bafkr4ifcoue3f52zpzpz2xei7dqhs3gajm326llyljbwisxkwea7hbowyy"
            );
        }
    }

    #[tokio::test]
    async fn compiled_routing_key_guest_wrapper_matches_golden_vector() {
        let bytes = compiled_routing_key_probe_bytes();
        let (mut store, probe, _publisher) = linked_routing_key_probe_bytes(&bytes).await;

        for _ in 0..2 {
            let (key,) = probe
                .call_async(&mut store, ())
                .await
                .expect("call compiled routing-key probe");
            assert_eq!(
                key,
                "bafkr4ifcoue3f52zpzpz2xei7dqhs3gajm326llyljbwisxkwea7hbowyy"
            );
        }
    }

    fn charged_oneshot_fuel(store: &Store<ComponentRunStates>, total_budget: u64) -> u64 {
        let scheduler = &store.data().fuel_scheduler;
        let settled = total_budget - scheduler.total_remaining.expect("one-shot total ledger");
        let current = store.get_fuel().expect("read one-shot Store fuel");
        settled
            + scheduler
                .live_slice
                .map_or(0, |slice| slice.consumed(current))
    }

    #[tokio::test]
    async fn oneshot_fuel_tiny_p3_guest_exhausts_explicitly() {
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");

        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(1_337, 10_000, 0))
            .build()
            .await
            .expect("build budgeted P3 spinning component");
        assert_eq!(
            proc.store.get_fuel().expect("read prepared P3 fuel"),
            0,
            "construction installed executable fuel before Proc::run"
        );
        assert_eq!(
            proc.store.data().fuel_scheduler.current_decision(),
            FuelDecision::Grant(1_337)
        );

        let error = tokio::time::timeout(std::time::Duration::from_secs(5), proc.run())
            .await
            .expect("budgeted P3 spinning component timed out")
            .expect_err("budgeted P3 spinning component must exhaust fuel");
        let message = format!("{error:#}");
        assert!(message.contains("one-shot total fuel authority exhausted"));
        assert!(!message.contains("all fuel consumed by WebAssembly"));
    }

    #[tokio::test]
    async fn oneshot_fuel_rearms_the_final_partial_yield_interval() {
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");

        for authority in [12_500, 15_000, 25_000, 100_001] {
            let (runtime_engine, _publisher) =
                crate::engine::runtime_engine().expect("component runtime engine");
            let observer = FuelObserver::default();
            let (builder, _handles) = Builder::ordinary(
                Program::Bytes(bytecode.clone()),
                tokio::io::empty(),
                tokio::io::sink(),
                tokio::io::sink(),
                FilesystemOwnership::test(),
            );
            let proc = builder
                .with_runtime_engine(runtime_engine)
                .with_fuel_scheduler(FuelScheduler::new_oneshot(authority, authority, 0))
                .with_fuel_observer(observer.clone())
                .build()
                .await
                .expect("build budgeted P3 spinning component");

            let error = tokio::time::timeout(std::time::Duration::from_secs(5), proc.run())
                .await
                .expect("budgeted P3 spinning component timed out")
                .expect_err("budgeted P3 spinning component must exhaust fuel");
            let message = format!("{error:#}");
            assert!(message.contains("one-shot total fuel authority exhausted"));
            assert!(!message.contains("all fuel consumed by WebAssembly"));

            let updates = observer.updates();
            let consumed: u64 = updates.iter().map(|update| update.consumed).sum();
            assert!(
                consumed >= authority,
                "authority {authority} settled only {consumed} fuel: {updates:?}"
            );
            assert!(
                consumed <= authority + 4,
                "authority {authority} crossed its final yield interval: {updates:?}"
            );
        }
    }

    #[tokio::test]
    async fn oneshot_fuel_compiled_p3_host_calls_cannot_mint_total_authority() {
        const TOTAL_BUDGET: u64 = 25_000;
        let bytes = compiled_routing_key_probe_bytes();
        let (mut store, probe, _publisher) = linked_routing_key_probe_bytes_with_fuel(
            &bytes,
            FuelScheduler::new_oneshot(TOTAL_BUDGET, 100_000, 0),
            None,
        )
        .await;

        let mut completed = 0;
        let failure = loop {
            match probe.call_async(&mut store, ()).await {
                Ok((key,)) => {
                    assert_eq!(
                        key,
                        "bafkr4ifcoue3f52zpzpz2xei7dqhs3gajm326llyljbwisxkwea7hbowyy"
                    );
                    completed += 1;
                    assert!(completed < 10_000, "one-shot guest did not exhaust");
                }
                Err(error) => break error,
            }
        };

        assert!(completed > 1, "test did not exercise repeated host returns");
        assert_eq!(charged_oneshot_fuel(&store, TOTAL_BUDGET), TOTAL_BUDGET);
        assert!(
            format!("{failure:#}").contains("one-shot total fuel authority exhausted"),
            "unexpected one-shot failure: {failure:#}"
        );
    }

    #[tokio::test]
    async fn oneshot_fuel_compiled_p3_host_calls_share_one_epoch_limit() {
        const TOTAL_BUDGET: u64 = 25_000;
        const MAX_PER_EPOCH: u64 = 10_000;
        let bytes = compiled_routing_key_probe_bytes();
        let observer = FuelObserver::default();
        let (mut store, probe, mut publisher) = linked_routing_key_probe_bytes_with_fuel(
            &bytes,
            FuelScheduler::new_oneshot(TOTAL_BUDGET, MAX_PER_EPOCH, 0),
            Some(observer.clone()),
        )
        .await;

        let mut completed = 0;
        loop {
            let mut call = Box::pin(probe.call_async(&mut store, ()));
            match tokio::time::timeout(std::time::Duration::from_millis(20), &mut call).await {
                Ok(Ok(_)) => {
                    completed += 1;
                    assert!(completed < 10_000, "one-shot P3 guest did not suspend");
                }
                Ok(Err(error)) => {
                    panic!("one-shot P3 guest terminated before epoch wake: {error:#}")
                }
                Err(_) => {
                    publisher.tick();
                    call.await
                        .expect("host-call-heavy guest resumes after epoch wake");
                    break;
                }
            }
        }

        assert!(completed > 1, "test did not exercise repeated host returns");
        assert!(observer
            .decisions
            .lock()
            .expect("fuel decision lock")
            .contains(&FuelDecision::Suspend));
        assert!(charged_oneshot_fuel(&store, TOTAL_BUDGET) > MAX_PER_EPOCH);
    }

    #[tokio::test]
    async fn oneshot_fuel_compiled_p3_spans_epochs_without_resetting_total() {
        const TOTAL_BUDGET: u64 = 25_000;
        const MAX_PER_EPOCH: u64 = 10_000;
        let bytes = compiled_routing_key_probe_bytes();
        let observer = FuelObserver::default();
        let (mut store, probe, mut publisher) = linked_routing_key_probe_bytes_with_fuel(
            &bytes,
            FuelScheduler::new_oneshot(TOTAL_BUDGET, MAX_PER_EPOCH, 0),
            Some(observer.clone()),
        )
        .await;

        let mut completed = 0;
        loop {
            publisher.tick();
            match probe.call_async(&mut store, ()).await {
                Ok(_) => {
                    completed += 1;
                    assert!(
                        completed < 10_000,
                        "multi-epoch one-shot guest did not exhaust"
                    );
                }
                Err(_) => break,
            }
        }

        let observations = observer.observations();
        assert!(
            observations.len() >= 2,
            "guest did not cross multiple production epochs: {observations:?}"
        );
        assert!(observations.iter().all(|sample| {
            sample.measured_consumption <= MAX_PER_EPOCH && sample.budget <= MAX_PER_EPOCH
        }));
        assert_eq!(charged_oneshot_fuel(&store, TOTAL_BUDGET), TOTAL_BUDGET);
    }

    #[tokio::test]
    async fn oneshot_fuel_compiled_p3_consumes_a_final_partial_grant() {
        const CALIBRATION_TOTAL: u64 = 100_000;
        const FINAL_PARTIAL: u64 = 1_337;
        let bytes = compiled_routing_key_probe_bytes();
        let (mut calibration_store, calibration_probe, _calibration_publisher) =
            linked_routing_key_probe_bytes_with_fuel(
                &bytes,
                FuelScheduler::new_oneshot(CALIBRATION_TOTAL, CALIBRATION_TOTAL, 0),
                None,
            )
            .await;
        calibration_probe
            .call_async(&mut calibration_store, ())
            .await
            .expect("calibrate one compiled P3 probe call");
        let first_call_fuel = charged_oneshot_fuel(&calibration_store, CALIBRATION_TOTAL);
        assert!(first_call_fuel > 0);

        let total_budget = first_call_fuel + FINAL_PARTIAL;
        let observer = FuelObserver::default();
        let (mut store, probe, mut publisher) = linked_routing_key_probe_bytes_with_fuel(
            &bytes,
            FuelScheduler::new_oneshot(total_budget, CALIBRATION_TOTAL, 0),
            Some(observer.clone()),
        )
        .await;
        probe
            .call_async(&mut store, ())
            .await
            .expect("first budgeted compiled P3 probe call");
        assert_eq!(charged_oneshot_fuel(&store, total_budget), first_call_fuel);

        publisher.tick();
        let error = probe
            .call_async(&mut store, ())
            .await
            .expect_err("the second compiled P3 probe must exhaust the partial grant");
        let message = format!("{error:#}");
        assert!(message.contains("one-shot total fuel authority exhausted"));
        assert!(!message.contains("all fuel consumed by WebAssembly"));

        let observations = observer.observations();
        let final_epoch = observations
            .iter()
            .find(|sample| sample.budget > 0 && sample.budget <= FINAL_PARTIAL)
            .unwrap_or_else(|| {
                panic!("no final partial epoch grant was observed: {observations:?}")
            });
        assert!(
            final_epoch.measured_consumption > 0,
            "old-epoch work was not charged before the final epoch opened"
        );
        assert!(observer.updates().iter().any(|update| {
            update.consumed == final_epoch.measured_consumption
                && update.decision == FuelDecision::Grant(final_epoch.budget)
        }));
        assert_eq!(charged_oneshot_fuel(&store, total_budget), total_budget);
    }

    #[tokio::test]
    async fn real_p3_transport_failure_reaches_the_cell_root() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let artifact =
            root.join("target/authority-probe/wasm32-wasip3/release/authority_probe.wasm");
        assert!(
            artifact.is_file(),
            "authority-probe artifact missing; run `make authority-probe`: {}",
            artifact.display()
        );
        let bytes = std::fs::read(&artifact)
            .unwrap_or_else(|error| panic!("read {}: {error}", artifact.display()));
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let _ticker = EpochTicker::start(Arc::clone(&engine));
        let (stderr_read, stderr_write) = tokio::io::duplex(64 * 1024);
        let (mut builder, _handles) = Builder::ordinary(
            Program::Bytes(bytes),
            tokio::io::empty(),
            tokio::io::sink(),
            stderr_write,
            FilesystemOwnership::test(),
        );
        builder.granted_transport =
            crate::p3::GrantedTransport::from_parts(FailingTransportReader, FailingTransportWriter);
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_args(vec!["authority-probe".into(), "enumerate".into()])
            .build()
            .await
            .expect("build transport-failure P3 probe");

        let run_error = tokio::time::timeout(std::time::Duration::from_secs(5), proc.run())
            .await
            .expect("transport-failure P3 probe timed out")
            .expect_err("transport failure must fail the Cell root");
        assert!(
            run_error
                .to_string()
                .contains("guest returned non-zero exit status"),
            "unexpected Cell root error: {run_error:#}"
        );

        let mut stderr = Vec::new();
        let mut stderr_read = stderr_read;
        stderr_read
            .read_to_end(&mut stderr)
            .await
            .expect("read transport-failure stderr");
        let stderr = String::from_utf8(stderr).expect("transport-failure stderr UTF-8");
        assert!(
            stderr.contains("P3 transport failed: transport read failed")
                || stderr.contains("P3 transport failed: transport write failed"),
            "guest did not report the transport completion error: {stderr:?}"
        );
    }

    #[tokio::test]
    async fn linked_production_import_leaves_the_live_grant_installed() {
        let (mut store, probe, _publisher) = linked_routing_key_probe().await;
        let before = store.get_fuel().unwrap();
        let grant = store.data().fuel_scheduler.live_slice.unwrap();
        probe.call_async(&mut store, ()).await.unwrap();
        assert!(store.get_fuel().unwrap() < before);
        assert_eq!(store.data().fuel_scheduler.live_slice, Some(grant));
    }

    #[tokio::test]
    async fn epoch_callback_settles_before_a_pending_import() {
        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let module = wasmtime::Module::new(
            &engine,
            r#"
                (module
                    (import "host" "block" (func $block))
                    (func (export "run")
                        call $block))
            "#,
        )
        .expect("blocking core module");
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap_async(
                "host",
                "block",
                |_caller: wasmtime::Caller<'_, ComponentRunStates>, (): ()| {
                    Box::new(std::future::pending::<()>())
                },
            )
            .expect("link blocking host import");

        let observer = FuelObserver::default();
        let mut store = Store::new(
            &engine,
            component_test_state_with_runtime(
                FuelScheduler::new_oneshot(25_000, 10_000, 0),
                Some(observer.clone()),
                &runtime_engine,
            ),
        );
        install_fuel_slice(&mut store.as_context_mut(), 10_000)
            .expect("initial callback test fuel");
        install_epoch_fuel_callback(&mut store);
        install_fuel_hooks(&mut store);
        store.set_epoch_deadline(1);
        let instance = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate blocking core module");
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .expect("run export");

        publisher.tick();
        let mut call = Box::pin(run.call_async(&mut store, ()));
        let first_poll = std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
        assert!(first_poll.is_pending(), "blocking host import completed");
        let observations = observer.observations();
        assert_eq!(observations.len(), 1);
        assert!(observations[0].measured_consumption > 0);
        drop(call);
        assert_eq!(store.data().opened_epoch, 1);
    }

    #[tokio::test]
    async fn epoch_settles_once_across_a_subsequent_import() {
        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let module = wasmtime::Module::new(
            &engine,
            r#"
                (module
                    (import "host" "ping" (func $ping))
                    (func (export "run")
                        call $ping))
            "#,
        )
        .expect("epoch probe module");
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap("host", "ping", || {})
            .expect("link host import");

        let observer = FuelObserver::default();
        let mut store = Store::new(
            &engine,
            component_test_state_with_runtime(
                FuelScheduler::new_oneshot(25_000, 10_000, 0),
                Some(observer.clone()),
                &runtime_engine,
            ),
        );
        install_fuel_slice(&mut store.as_context_mut(), 10_000).expect("initial fuel");
        install_epoch_fuel_callback(&mut store);
        install_fuel_hooks(&mut store);
        store.set_epoch_deadline(1);
        let instance = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate epoch probe module");
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .expect("run export");

        publisher.tick();
        run.call_async(&mut store, ())
            .await
            .expect("host return after epoch callback");

        assert_eq!(store.data().opened_epoch, 1);
        let observations = observer.observations();
        let updates = observer.updates();
        assert_eq!(observations.len(), 1, "epoch opened more than once");
        assert_eq!(updates.len(), 1, "only the epoch retired the grant");
        assert_eq!(observations[0].measured_consumption, updates[0].consumed);
    }

    #[tokio::test]
    async fn epoch_slow_path_coalesces_published_ticks() {
        const TOTAL_BUDGET: u64 = 25_000;
        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let module = wasmtime::Module::new(
            &engine,
            r#"
                (module
                    (func (export "run")
                        (loop $spin
                            br $spin)))
            "#,
        )
        .expect("spinning core module");
        let observer = FuelObserver::default();
        let mut store = Store::new(
            &engine,
            component_test_state_with_runtime(
                FuelScheduler::new_oneshot(TOTAL_BUDGET, TOTAL_BUDGET, 0),
                Some(observer.clone()),
                &runtime_engine,
            ),
        );
        install_fuel_slice(&mut store.as_context_mut(), TOTAL_BUDGET)
            .expect("initial out-of-gas callback fuel");
        install_epoch_fuel_callback(&mut store);
        install_fuel_hooks(&mut store);
        store.set_epoch_deadline(1);
        let instance = wasmtime::Linker::new(&engine)
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate spinning core module");
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .expect("run export");

        assert_eq!(publisher.tick(), 1);
        assert_eq!(publisher.tick(), 2);
        assert_eq!(publisher.tick(), 3);
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run.call_async(&mut store, ()),
        )
        .await
        .expect("spinning core module timed out")
        .expect_err("spinning core module must exhaust total authority");
        assert!(format!("{error:#}").contains("one-shot total fuel authority exhausted"));

        assert_eq!(store.data().opened_epoch, 3);
        assert_eq!(
            observer.observations().len(),
            1,
            "coalesced ticks opened more than one allowance"
        );
        let updates = observer.updates();
        let consumed: u64 = updates.iter().map(|update| update.consumed).sum();
        assert!(consumed >= TOTAL_BUDGET, "under-counted fuel: {updates:?}");
        assert!(
            consumed <= TOTAL_BUDGET + 4,
            "coalesced ticks minted fuel: {updates:?}"
        );
    }

    #[tokio::test]
    async fn synchronized_epoch_return_installs_only_the_final_authority() {
        for final_authority in [1, 100, 1337, 9999] {
            let total_budget = final_authority + 2;
            let (runtime_engine, publisher) =
                crate::engine::runtime_engine().expect("component runtime engine");
            let engine = runtime_engine.engine();
            let module = wasmtime::Module::new(
                &engine,
                r#"
                    (module
                        (import "host" "tighten-and-tick" (func $tighten-and-tick))
                        (global $counter (mut i32) (i32.const 0))
                        (func (export "run")
                            call $tighten-and-tick
                            (loop $spin
                                global.get $counter
                                i32.const 1
                                i32.add
                                global.set $counter
                                br $spin)))
                "#,
            )
            .expect("mid-chunk core module");
            let publisher = Arc::new(std::sync::Mutex::new(publisher));
            let callback_publisher = Arc::clone(&publisher);
            let mut linker = wasmtime::Linker::new(&engine);
            linker
                .func_wrap(
                    "host",
                    "tighten-and-tick",
                    move |mut caller: wasmtime::Caller<'_, ComponentRunStates>| {
                        caller.data_mut().fuel_scheduler.epoch_limit = Some(final_authority);
                        callback_publisher
                            .lock()
                            .expect("epoch publisher lock")
                            .tick();
                    },
                )
                .expect("link epoch trigger");

            let observer = FuelObserver::default();
            let mut store = Store::new(
                &engine,
                component_test_state_with_runtime(
                    FuelScheduler::new_oneshot(total_budget, total_budget, 0),
                    Some(observer.clone()),
                    &runtime_engine,
                ),
            );
            install_fuel_slice(&mut store.as_context_mut(), total_budget)
                .expect("initial mid-chunk fuel");
            install_epoch_fuel_callback(&mut store);
            install_fuel_hooks(&mut store);
            store.set_epoch_deadline(1);
            let instance = linker
                .instantiate_async(&mut store, &module)
                .await
                .expect("instantiate mid-chunk core module");
            let run = instance
                .get_typed_func::<(), ()>(&mut store, "run")
                .expect("run export");

            let error = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                run.call_async(&mut store, ()),
            )
            .await
            .expect("mid-chunk core module did not reach total exhaustion")
            .expect_err("mid-chunk core module must exhaust total authority");
            assert!(format!("{error:#}").contains("one-shot total fuel authority exhausted"));

            let updates = observer.updates();
            assert_eq!(updates.len(), 2, "unexpected settlement trace: {updates:?}");
            assert_eq!(updates[0].consumed, 2, "entry and call precede renewal");
            assert_eq!(updates[0].decision, FuelDecision::Grant(final_authority));
            assert!(
                updates[1].consumed >= final_authority,
                "guest executed less than the final authority: {updates:?}"
            );
            // The fixture loop has five fixed-cost operators. Crossing after
            // its first operator can execute at most four more fuel units.
            assert!(
                updates[1].consumed <= final_authority + 4,
                "guest executed beyond one inter-checkpoint segment: {updates:?}"
            );
            assert_eq!(updates[1].decision, FuelDecision::Exhausted);
            let measured_consumption: u64 = updates.iter().map(|update| update.consumed).sum();
            assert!(measured_consumption >= total_budget);
            assert!(measured_consumption <= total_budget + 4);
        }
    }

    #[test]
    fn routing_key_registration_does_not_require_a_guest_import() {
        let engine = crate::engine::wasm_engine().expect("component engine");
        let component = Component::new(&engine, "(component)").expect("empty component");
        assert!(component
            .component_type()
            .imports(&engine)
            .all(|(name, _)| name != "wetware:routing/key@0.1.0"));

        let mut linker = Linker::new(&engine);
        add_routing_key_to_linker(&mut linker).expect("install routing-key import");
        linker
            .instantiate_pre(&component)
            .expect("extra routing-key host support must not affect a non-importing component");
    }

    #[test]
    fn routing_key_import_is_registered_for_ordinary_and_pid0_linkers() {
        let engine = crate::engine::wasm_engine().expect("component engine");
        let component = Component::new(&engine, ROUTING_KEY_PROBE_COMPONENT)
            .expect("routing-key probe component");

        let mut ordinary = Linker::new(&engine);
        add_routing_key_to_linker(&mut ordinary).expect("ordinary routing-key import");
        ordinary
            .instantiate_pre(&component)
            .expect("ordinary linker satisfies routing-key import");

        let mut pid0 = Linker::new(&engine);
        add_routing_key_to_linker(&mut pid0).expect("PID0 routing-key import");
        add_pid0_readiness_to_linker(&mut pid0).expect("install private PID0 import");
        pid0.instantiate_pre(&component)
            .expect("PID0 linker satisfies routing-key import");
    }

    fn private_kernel_import_component() -> Vec<u8> {
        use wit_component::{ComponentEncoder, StringEncoding};
        use wit_parser::{ManglingAndAbi, Resolve};

        let mut resolve = Resolve::default();
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std/kernel/wit");
        let (package, _) = resolve.push_dir(wit).expect("parse private kernel WIT");
        let world = resolve
            .select_world(&[package], Some("pid0"))
            .expect("select private PID0 world");
        let mut module = wit_component::dummy_module(&resolve, world, ManglingAndAbi::Standard32);
        wit_component::embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8)
            .expect("embed private PID0 component metadata");
        ComponentEncoder::default()
            .module(&module)
            .expect("encode private PID0 core module")
            .validate(true)
            .encode()
            .expect("encode private PID0 component")
    }

    fn kernel_fixture(transport: &str, readiness: &str, command: bool, start: bool) -> Vec<u8> {
        let run = if command {
            r#"
            (func $run async (result (result))
                (canon lift (core func $instance "run") async))
            (instance (export (interface "wasi:cli/run@0.3.0"))
                (export "run" (func $run)))
            "#
        } else {
            ""
        };
        wat::parse_str(format!(
            r#"(component
                {transport}
                {readiness}
                (core module $module
                    (func $trap unreachable)
                    (func (export "initialize") (result i32) i32.const 0)
                    {}
                    (func (export "run") unreachable))
                (core instance $instance (instantiate $module))
                (func $initialize (result (result)) (canon lift (core func $instance "initialize")))
                (instance (export (interface "wetware:kernel-runtime/boot@1.0.0"))
                    (export "initialize" (func $initialize)))
                {run})"#,
            if start { "(start $trap)" } else { "" },
        ))
        .expect("kernel fixture WAT")
    }

    const KERNEL_TRANSPORT_IMPORT: &str = r#"
        (import "wetware:transport/connection@0.2.0" (instance
            (type $error (variant (case "failed" string)))
            (export "transport-error" (type $transport-error (eq $error)))
            (export "open" (func (param "outgoing" (stream u8))
                (result (tuple (stream u8) (future (result (error $transport-error)))))))))
    "#;

    const KERNEL_READINESS_IMPORT: &str = r#"
        (import "wetware:kernel-runtime/readiness@1.0.0" (instance
            (type $error (enum "stale-generation"))
            (export "ready-error" (type $ready-error (eq $error)))
            (export "kernel-ready" (func (result (result (error $ready-error)))))))
    "#;

    fn prepare_kernel_fixture(bytes: &[u8]) -> Result<()> {
        let (engine, _publisher) = crate::engine::runtime_engine()?;
        ValidatedKernel::compile(&engine, bytes)?;
        Ok(())
    }

    #[test]
    fn static_kernel_validation_requires_imported_members() {
        for (transport, readiness, required) in [
            ("", KERNEL_READINESS_IMPORT, "open"),
            (
                r#"(import "wetware:transport/connection@0.2.0" (instance))"#,
                KERNEL_READINESS_IMPORT,
                "open",
            ),
            (
                r#"(import "wetware:transport/connection@0.2.0" (instance
                    (type $error (variant (case "failed" string)))
                    (export "transport-error" (type (eq $error)))))"#,
                KERNEL_READINESS_IMPORT,
                "open",
            ),
            (KERNEL_TRANSPORT_IMPORT, "", "kernel-ready"),
            (
                KERNEL_TRANSPORT_IMPORT,
                r#"(import "wetware:kernel-runtime/readiness@1.0.0" (instance))"#,
                "kernel-ready",
            ),
            (
                KERNEL_TRANSPORT_IMPORT,
                r#"(import "wetware:kernel-runtime/readiness@1.0.0" (instance
                    (type $error (enum "stale-generation"))
                    (export "ready-error" (type (eq $error)))))"#,
                "kernel-ready",
            ),
            (
                r#"(import "wetware:transport/connection@0.2.0" (instance
                    (export "open" (type (sub resource)))))"#,
                KERNEL_READINESS_IMPORT,
                "open",
            ),
        ] {
            let bytes = kernel_fixture(transport, readiness, true, false);
            let error = prepare_kernel_fixture(&bytes)
                .expect_err("a missing function must not satisfy the kernel contract");
            let failure = error.downcast_ref::<KernelValidationError>().unwrap();
            assert_eq!(failure.kind(), KernelValidationFailure::Compatibility);
            assert!(format!("{error:#}").contains(required), "{error:#}");
        }
    }

    #[test]
    fn static_kernel_validation_checks_required_function_signatures() {
        for (transport, readiness, required) in [
            (
                r#"(import "wetware:transport/connection@0.2.0" (instance
                    (export "open" (func))))"#,
                KERNEL_READINESS_IMPORT,
                "open",
            ),
            (
                KERNEL_TRANSPORT_IMPORT,
                r#"(import "wetware:kernel-runtime/readiness@1.0.0" (instance
                    (export "kernel-ready" (func))))"#,
                "kernel-ready",
            ),
        ] {
            let bytes = kernel_fixture(transport, readiness, true, false);
            let error = prepare_kernel_fixture(&bytes).expect_err("wrong required function type");
            let failure = error.downcast_ref::<KernelValidationError>().unwrap();
            assert_eq!(failure.kind(), KernelValidationFailure::Compatibility);
            assert!(format!("{error:#}").contains(required), "{error:#}");
        }
    }

    #[test]
    fn static_kernel_validation_requires_native_command_and_supported_imports() {
        let no_command = kernel_fixture(
            KERNEL_TRANSPORT_IMPORT,
            KERNEL_READINESS_IMPORT,
            false,
            false,
        );
        let unsupported = kernel_fixture(
            &format!(
                r#"{KERNEL_TRANSPORT_IMPORT}
                    (import "unsupported:host/api@1.0.0" (instance (export "call" (func))))"#,
            ),
            KERNEL_READINESS_IMPORT,
            true,
            false,
        );
        for (bytes, message) in [
            (no_command, "wasi:cli/run"),
            (unsupported, "unsupported:host/api"),
        ] {
            let error = prepare_kernel_fixture(&bytes).expect_err("incompatible kernel");
            let failure = error.downcast_ref::<KernelValidationError>().unwrap();
            assert_eq!(failure.kind(), KernelValidationFailure::Compatibility);
            assert!(format!("{error:#}").contains(message), "{error:#}");
        }
    }

    #[test]
    fn static_kernel_validation_does_not_execute_start_and_binds_exact_bytes() {
        let bytes = kernel_fixture(KERNEL_TRANSPORT_IMPORT, KERNEL_READINESS_IMPORT, true, true);
        let (engine, _publisher) = crate::engine::runtime_engine().unwrap();
        let validated = ValidatedKernel::compile(&engine, &bytes)
            .expect("static preparation must not run the trapping start function");
        assert_eq!(validated.runtime_cid(), crate::routing_key::derive(&bytes));
    }

    #[test]
    fn static_kernel_validation_preserves_ordinary_cell_import_contract() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let engine = runtime.engine();
        let bytes = wat::parse_str(P3_NOOP_COMMAND).unwrap();
        let component = crate::engine::compile_component(&engine, &bytes).unwrap();
        let linker = production_linker(&engine, false, false).unwrap();
        validate_command(&component, &linker, false)
            .expect("ordinary P3 command has no kernel-only import requirements");
        assert_eq!(
            ValidatedKernel::compile(&runtime, &bytes)
                .err()
                .unwrap()
                .kind(),
            KernelValidationFailure::Compatibility,
        );
    }

    #[test]
    fn static_kernel_validation_classifies_invalid_bytes_and_enforces_size_limit() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let module = wat::parse_str("(module)").unwrap();
        let failure = ValidatedKernel::compile(&runtime, &module).err().unwrap();
        assert_eq!(
            failure.kind(),
            KernelValidationFailure::InvalidComponent,
            "{failure:#}"
        );
        assert_eq!(
            ValidatedKernel::compile(&runtime, b"not a component")
                .err()
                .unwrap()
                .kind(),
            KernelValidationFailure::InvalidComponent,
        );
        assert_eq!(
            ValidatedKernel::compile(&runtime, &vec![0; crate::sched::MAX_COMPONENT_BYTES + 1])
                .err()
                .unwrap()
                .kind(),
            KernelValidationFailure::SizeLimit,
        );
    }

    fn pad_component(mut bytes: Vec<u8>, target: usize) -> Vec<u8> {
        // An empty-name custom section changes exact byte identity but leaves
        // component semantics intact. Account for the section-length LEB.
        let mut payload_len = target - bytes.len() - 2;
        let header = loop {
            let mut remaining = payload_len;
            let mut header = vec![0];
            loop {
                let byte = (remaining & 0x7f) as u8;
                remaining >>= 7;
                header.push(byte | if remaining == 0 { 0 } else { 0x80 });
                if remaining == 0 {
                    break;
                }
            }
            let actual = bytes.len() + header.len() + payload_len;
            if actual == target {
                break header;
            }
            payload_len -= actual - target;
        };
        bytes.extend(header);
        bytes.resize(target, 0);
        bytes
    }

    #[test]
    fn static_kernel_validation_accepts_exactly_eight_mib() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let bytes = pad_component(
            kernel_fixture(
                KERNEL_TRANSPORT_IMPORT,
                KERNEL_READINESS_IMPORT,
                true,
                false,
            ),
            crate::sched::MAX_COMPONENT_BYTES,
        );
        assert_eq!(bytes.len(), 8 * 1024 * 1024);
        let validated = ValidatedKernel::compile(&runtime, &bytes).unwrap();
        assert_eq!(validated.runtime_cid(), crate::routing_key::derive(&bytes));
    }

    #[test]
    #[ignore = "requires WW_KERNEL_VALIDATION_FIXTURE and an isolated WW_CWASM_DIR"]
    fn measure_packaged_kernel_validation() {
        let fixture = std::env::var("WW_KERNEL_VALIDATION_FIXTURE").expect("packaged PID0 fixture");
        let wasm = std::fs::read(fixture).unwrap();
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let near_limit = pad_component(wasm.clone(), crate::sched::MAX_COMPONENT_BYTES);
        for (name, bytes) in [
            ("packaged", &wasm),
            ("near-limit-custom-section", &near_limit),
        ] {
            for temperature in ["cold", "warm"] {
                let start = std::time::Instant::now();
                let validated = ValidatedKernel::compile(&runtime, bytes).unwrap();
                eprintln!(
                    "kernel-validation {name} {temperature} bytes={} elapsed_ms={} cid={} cache={:?}",
                    bytes.len(),
                    start.elapsed().as_millis(),
                    validated.runtime_cid(),
                    crate::engine::wasmtime_cache_metrics().snapshot(),
                );
                drop(validated);
            }
        }
    }

    #[tokio::test]
    async fn validated_kernel_cannot_be_used_by_an_ordinary_cell() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let bytes = kernel_fixture(
            KERNEL_TRANSPORT_IMPORT,
            KERNEL_READINESS_IMPORT,
            true,
            false,
        );
        let validated = ValidatedKernel::compile(&runtime, &bytes).unwrap();
        let (builder, _handles) = Builder::ordinary(
            Program::ValidatedKernel(Arc::new(validated)),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let error = builder
            .with_runtime_engine(runtime)
            .build()
            .await
            .err()
            .unwrap();
        assert!(error
            .to_string()
            .contains("requires kernel construction mode"));
    }

    fn kernel_test_builder(
        program: Program,
    ) -> (Builder, tempfile::TempDir, Arc<authority::KernelReadyGate>) {
        let staging = tempfile::tempdir().unwrap();
        let filesystem = FilesystemOwnership::test();
        let cid = crate::routing_key::derive(b"unused test root");
        let tree = Arc::new(crate::vfs::CidTree::new(
            cid,
            ipfs::HttpClient::new("http://127.0.0.1:1".into()),
            staging.path().to_owned(),
            Arc::clone(filesystem.resources.host()),
            filesystem.scope.clone(),
        ));
        let (_epoch_tx, epoch_rx) = tokio::sync::watch::channel(authority::Epoch {
            seq: 1,
            head: cid.to_bytes(),
            root: Some(cid),
        });
        let gate = Arc::new(authority::KernelReadyGate::new(epoch_rx));
        let (builder, _handles) = Builder::kernel(
            program,
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            tree,
            Arc::clone(&gate),
            filesystem,
        );
        (builder, staging, gate)
    }

    #[tokio::test]
    async fn kernel_builder_bytes_and_precompiled_enforce_the_shared_contract() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let bytes = wat::parse_str(P3_NOOP_COMMAND).unwrap();
        let compiled = crate::engine::compile_component(&runtime.engine(), &bytes).unwrap();
        for program in [
            Program::Bytes(bytes),
            Program::Precompiled(Arc::new(compiled)),
        ] {
            let (builder, _staging, _gate) = kernel_test_builder(program);
            let completion = builder.filesystem_completion();
            let error = builder
                .with_runtime_engine(runtime.clone())
                .build()
                .await
                .err()
                .unwrap();
            assert!(format!("{error:#}")
                .contains("must import function wetware:transport/connection@0.2.0#open"));
            assert_eq!(completion.wait().await, Ok(()));
        }
    }

    #[tokio::test]
    async fn validated_kernel_builder_reuses_preparation_without_committing_readiness() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let bytes = wat::parse_str(include_str!("../tests/fixtures/kernel-command.wat")).unwrap();
        let validated = Arc::new(ValidatedKernel::compile(&runtime, &bytes).unwrap());
        let (builder, _staging, gate) = kernel_test_builder(Program::ValidatedKernel(validated));
        let completion = builder.filesystem_completion();
        let proc = builder.with_runtime_engine(runtime).build().await.unwrap();
        assert!(!gate.is_ready());
        assert!(proc
            .run()
            .await
            .unwrap_err()
            .to_string()
            .contains("exited before kernel_ready"));
        assert!(!gate.is_ready());
        assert_eq!(completion.wait().await, Ok(()));
    }

    #[tokio::test]
    async fn validated_kernel_builder_rejects_a_different_engine() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let (other, _other_publisher) = crate::engine::runtime_engine().unwrap();
        let bytes = wat::parse_str(include_str!("../tests/fixtures/kernel-command.wat")).unwrap();
        let validated = Arc::new(ValidatedKernel::compile(&runtime, &bytes).unwrap());
        let (builder, _staging, _gate) = kernel_test_builder(Program::ValidatedKernel(validated));
        let error = builder
            .with_runtime_engine(other)
            .build()
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("different runtime engine"));
    }

    #[test]
    fn private_kernel_import_is_absent_from_ordinary_child_linker() {
        let engine = crate::engine::wasm_engine().expect("component engine");
        let component = Component::from_binary(&engine, &private_kernel_import_component())
            .expect("private import component");

        let mut ordinary = Linker::<ComponentRunStates>::new(&engine);
        add_p3_wasi_to_linker(&mut ordinary).expect("install ordinary P3 WASI imports");
        let error = match ordinary.instantiate_pre(&component) {
            Ok(_) => panic!("ordinary child linker must not satisfy private PID0 import"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("wetware:kernel-runtime/readiness@1.0.0"),
            "unexpected missing-import error: {error}"
        );

        let mut pid0 = Linker::<ComponentRunStates>::new(&engine);
        add_p3_wasi_to_linker(&mut pid0).expect("install PID0 P3 WASI imports");
        add_pid0_readiness_to_linker(&mut pid0).expect("install private PID0 import");
        pid0.instantiate_pre(&component)
            .expect("PID0 linker satisfies private readiness import");
    }

    #[test]
    fn private_kernel_import_maps_gate_results_fail_closed() {
        use authority::Epoch;
        fn epoch(seq: u64) -> Epoch {
            Epoch {
                seq,
                head: Vec::new(),
                root: None,
            }
        }

        let (epoch_tx, epoch_rx) = tokio::sync::watch::channel(epoch(1));
        let gate = authority::KernelReadyGate::new(epoch_rx);

        assert!(matches!(
            commit_kernel_ready(&gate),
            Err(pid0_runtime::wetware::kernel_runtime::readiness::ReadyError::StaleGeneration)
        ));
        assert!(!gate.is_ready());
        gate.bind_generation(1);
        assert_eq!(commit_kernel_ready(&gate), Ok(()));
        assert!(gate.is_ready());

        epoch_tx.send_replace(epoch(2));
        assert!(matches!(
            commit_kernel_ready(&gate),
            Err(pid0_runtime::wetware::kernel_runtime::readiness::ReadyError::StaleGeneration)
        ));
        assert!(!gate.is_ready());
    }

    #[test]
    fn ordinary_builder_has_explicit_required_mechanisms() {
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(vec![0]),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        assert!(!builder.wasm_debug);
        assert!(builder.env.is_empty());
        assert!(builder.args.is_empty());
        assert!(matches!(builder.mode, ConstructionMode::Ordinary));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supplied_filesystem_ownership_uses_exactly_one_cleanup_root() {
        let (host_owner, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(4, 2, 1).unwrap(),
        )
        .unwrap();
        let resources = cache::CellResources::new(host.clone(), cache::CellLimits::new(1).unwrap());
        let ownership = FilesystemOwnership::try_new(resources).unwrap();
        assert_eq!(
            match host.try_filesystem_scope() {
                Ok(_) => panic!("cleanup root unexpectedly admitted"),
                Err(error) => error.kind(),
            },
            cache::AdmissionKind::CleanupObligation
        );

        let (mut builder, _handles) = Builder::ordinary(
            Program::Bytes(vec![0]),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            ownership,
        );
        assert_eq!(
            match host.try_filesystem_scope() {
                Ok(_) => panic!("cleanup root unexpectedly admitted"),
                Err(error) => error.kind(),
            },
            cache::AdmissionKind::CleanupObligation,
            "Builder must consume the supplied root instead of reserving a replacement",
        );
        let completion = builder.filesystem_completion();
        let finalizer = builder.take_filesystem_finalizer().unwrap();
        drop(builder);
        assert_eq!(finalizer.run().await, Ok(()));
        assert_eq!(completion.wait().await, Ok(()));

        let (scope, owner, finalizer, completion) =
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    match host.try_filesystem_scope() {
                        Ok(scope) => break scope,
                        Err(error) if error.kind() == cache::AdmissionKind::CleanupObligation => {
                            tokio::task::yield_now().await;
                        }
                        Err(error) => panic!("unexpected cleanup-root admission error: {error}"),
                    }
                }
            })
            .await
            .expect("cleanup root was not released after completion publication");
        drop(scope);
        drop(owner);
        assert_eq!(finalizer.run().await, Ok(()));
        assert_eq!(completion.wait().await, Ok(()));
        host_owner.close_admission();
        host_owner.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn process_setup_logical_overload_has_no_filesystem_effect() {
        let (host_owner, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(2, 2, 1).unwrap(),
        )
        .unwrap();
        let resources = cache::CellResources::new(host, cache::CellLimits::new(1).unwrap());
        let ownership = FilesystemOwnership::try_new(resources.clone()).unwrap();
        let held_logical = resources.try_logical_io().unwrap();
        let setup_events = Arc::new(AtomicUsize::new(0));
        let observed = setup_events.clone();
        let (runtime_engine, _publisher) = crate::engine::runtime_engine().unwrap();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(wat::parse_str(P3_NOOP_COMMAND).unwrap()),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            ownership,
        );
        let completion = builder.filesystem_completion();
        builder
            .filesystem_scope
            .set_test_hook(Arc::new(move |event| {
                if event.operation == cache::FilesystemOperation::ProcessSetup {
                    observed.fetch_add(1, Ordering::SeqCst);
                }
            }));
        let error = match builder.with_runtime_engine(runtime_engine).build().await {
            Ok(_) => panic!("overloaded process setup unexpectedly succeeded"),
            Err(error) => error,
        };
        assert_eq!(
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<cache::AdmissionError>())
                .map(cache::AdmissionError::kind),
            Some(cache::AdmissionKind::CellLogical),
        );
        assert_eq!(setup_events.load(Ordering::SeqCst), 0);
        drop(held_logical);
        assert_eq!(completion.wait().await, Ok(()));
        host_owner.close_admission();
        host_owner.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn process_setup_foreground_overload_has_no_filesystem_effect() {
        let (host_owner, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(2, 2, 1).unwrap(),
        )
        .unwrap();
        let resources = cache::CellResources::new(host.clone(), cache::CellLimits::new(1).unwrap());
        let ownership = FilesystemOwnership::try_new(resources).unwrap();
        let held_foreground = host.try_foreground().unwrap();
        let setup_events = Arc::new(AtomicUsize::new(0));
        let observed = setup_events.clone();
        let (runtime_engine, _publisher) = crate::engine::runtime_engine().unwrap();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(wat::parse_str(P3_NOOP_COMMAND).unwrap()),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            ownership,
        );
        let completion = builder.filesystem_completion();
        builder
            .filesystem_scope
            .set_test_hook(Arc::new(move |event| {
                if event.operation == cache::FilesystemOperation::ProcessSetup {
                    observed.fetch_add(1, Ordering::SeqCst);
                }
            }));
        let error = match builder.with_runtime_engine(runtime_engine).build().await {
            Ok(_) => panic!("overloaded process setup unexpectedly succeeded"),
            Err(error) => error,
        };
        assert_eq!(
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<cache::AdmissionError>())
                .map(cache::AdmissionError::kind),
            Some(cache::AdmissionKind::ForegroundProducer),
        );
        assert_eq!(setup_events.load(Ordering::SeqCst), 0);
        drop(held_foreground);
        assert_eq!(completion.wait().await, Ok(()));
        host_owner.close_admission();
        host_owner.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn process_setup_releases_admission_before_compilation() {
        let (host_owner, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(1, 2, 1).unwrap(),
        )
        .unwrap();
        let resources = cache::CellResources::new(host.clone(), cache::CellLimits::new(1).unwrap());
        let ownership = FilesystemOwnership::try_new(resources.clone()).unwrap();
        let (runtime_engine, _publisher) = crate::engine::runtime_engine().unwrap();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(wat::parse_str(P3_NOOP_COMMAND).unwrap()),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            ownership,
        );
        let completion = builder.filesystem_completion();
        let admission = Arc::new(std::sync::Mutex::new(None));
        let observed = admission.clone();
        let cleanup_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_cleanup = cleanup_paths.clone();
        let observed_host = host.clone();
        builder
            .filesystem_scope
            .set_test_hook(Arc::new(move |event| {
                if event.operation == cache::FilesystemOperation::ProcessSetup
                    && event.stage == cache::FsTestStage::Published
                {
                    // Probe synchronously after installation, before compilation.
                    // Release each probe before testing the next shared budget.
                    let cell = resources.try_logical_io().map(drop).map_err(|e| e.kind());
                    let host = observed_host
                        .try_logical_io()
                        .map(drop)
                        .map_err(|e| e.kind());
                    let foreground = observed_host
                        .try_foreground()
                        .map(drop)
                        .map_err(|e| e.kind());
                    let cleanup = observed_host
                        .try_filesystem_scope()
                        .map(drop)
                        .map_err(|e| e.kind());
                    *observed.lock().unwrap() = Some((cell, host, foreground, cleanup));
                }
                if event.operation == cache::FilesystemOperation::ProcessCleanup
                    && event.stage == cache::FsTestStage::Completed
                {
                    observed_cleanup.lock().unwrap().push(event.path.unwrap());
                }
            }));

        let proc = builder
            .with_runtime_engine(runtime_engine)
            .build()
            .await
            .unwrap();
        drop(proc);
        assert_eq!(completion.wait().await, Ok(()));
        host_owner.close_admission();
        host_owner.shutdown().await.unwrap();

        assert_eq!(
            admission.lock().unwrap().take(),
            Some((Ok(()), Ok(()), Ok(()), Err(cache::AdmissionKind::CleanupObligation))),
            "installed setup must release Cell/Host logical and foreground admission before compilation, while retaining cleanup ownership",
        );
        let paths = cleanup_paths.lock().unwrap();
        assert_eq!(paths.len(), 2, "both private directories must be cleaned");
        assert!(paths.iter().all(|path| !path.exists()));
    }

    #[test]
    #[allow(deprecated)]
    fn builder_sets_optional_execution_configuration() {
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(vec![0]),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let builder = builder
            .with_wasm_debug(true)
            .with_env(vec!["TEST=1".to_string()])
            .with_args(vec!["arg1".to_string()])
            .with_fuel_estimator(FuelEstimator::new(127));

        assert!(builder.wasm_debug);
        assert_eq!(builder.env.len(), 1);
        assert_eq!(builder.args.len(), 1);
        assert_eq!(builder.fuel_scheduler.quantum(), 127);
    }

    #[tokio::test]
    async fn oversized_component_is_rejected_before_compilation() {
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(vec![0; crate::sched::MAX_COMPONENT_BYTES + 1]),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );

        let error = match builder.with_runtime_engine(runtime_engine).build().await {
            Ok(_) => panic!("oversized component unexpectedly compiled"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("component exceeds the executable size limit"));
    }

    #[tokio::test]
    async fn filesystem_finalizer_covers_process_construction_failure() {
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let (mut builder, _handles) = Builder::ordinary(
            Program::Bytes(vec![0; crate::sched::MAX_COMPONENT_BYTES + 1]),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let completion = builder.filesystem_completion();
        let finalizer = builder
            .take_filesystem_finalizer()
            .expect("builder owns one filesystem finalizer");
        let finalizer_task = tokio::spawn(finalizer.run());

        let error = match builder.with_runtime_engine(runtime_engine).build().await {
            Ok(_) => panic!("oversized component unexpectedly compiled"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("component exceeds the executable size limit"));
        assert_eq!(completion.wait().await, Ok(()));
        assert_eq!(finalizer_task.await.unwrap(), Ok(()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_setup_construction_failure_cleans_private_paths_off_worker() {
        use std::future::Future;
        use std::task::Poll;

        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let bytes = wat::parse_str(P3_NOOP_COMMAND).expect("parse P3 no-op command");
        let (mut builder, _handles) = Builder::ordinary(
            Program::Bytes(bytes),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let owner_thread = std::thread::current().id();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        builder
            .filesystem_scope
            .set_test_hook(Arc::new(move |event| {
                if event.operation == cache::FilesystemOperation::ProcessCleanup
                    && event.stage == cache::FsTestStage::CleanupStarted
                {
                    if let Some(sender) = entered_tx.lock().unwrap().take() {
                        sender
                            .send((event.path.unwrap(), std::thread::current().id()))
                            .unwrap();
                        let receiver = release_rx.lock().unwrap().take().unwrap();
                        let _ = receiver.recv();
                    }
                }
            }));
        let completion = builder.filesystem_completion();
        let finalizer = builder.take_filesystem_finalizer().unwrap();
        let finalizer_task = tokio::spawn(finalizer.run());
        let build_task = tokio::spawn(
            builder
                .with_runtime_engine(runtime_engine)
                .fail_after_filesystem_setup()
                .build(),
        );

        let (private_path, cleanup_thread) = entered_rx.await.unwrap();
        assert_ne!(cleanup_thread, owner_thread);
        assert!(private_path.exists());
        let mut pending_completion = Box::pin(completion.wait());
        std::future::poll_fn(|context| {
            assert!(matches!(
                pending_completion.as_mut().poll(context),
                Poll::Pending
            ));
            Poll::Ready(())
        })
        .await;
        release_tx.send(()).unwrap();

        let error = match build_task.await.unwrap() {
            Ok(_) => panic!("post-setup construction unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(error
            .to_string()
            .contains("injected failure after process filesystem setup"));
        assert_eq!(finalizer_task.await.unwrap(), Ok(()));
        assert_eq!(completion.wait().await, Ok(()));
        assert!(!private_path.exists());
    }

    #[tokio::test]
    async fn process_store_drop_releases_filesystem_owner_before_completion() {
        use std::future::Future;
        use std::task::Poll;

        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let bytes = wat::parse_str(P3_NOOP_COMMAND).expect("parse P3 no-op command");
        let (mut builder, _handles) = Builder::ordinary(
            Program::Bytes(bytes),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let completion = builder.filesystem_completion();
        let finalizer = builder
            .take_filesystem_finalizer()
            .expect("builder owns one filesystem finalizer");
        let finalizer_task = tokio::spawn(finalizer.run());
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .build()
            .await
            .expect("build P3 no-op process");

        let mut pending_completion = Box::pin(completion.wait());
        std::future::poll_fn(|context| {
            assert!(matches!(
                pending_completion.as_mut().poll(context),
                Poll::Pending
            ));
            Poll::Ready(())
        })
        .await;
        drop(proc);

        assert_eq!(completion.wait().await, Ok(()));
        assert_eq!(finalizer_task.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn zero_budget_builds_without_executing_a_trapping_start_function() {
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let bytecode =
            wat::parse_str(P3_TRAPPING_START_COMMAND).expect("parse P3 trapping-start component");
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );

        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(0, 10_000, 0))
            .build()
            .await
            .expect("zero-budget construction must not execute the start function");
        assert_eq!(
            proc.store.get_fuel().expect("read zero-budget fuel"),
            0,
            "zero-budget construction installed executable physical fuel"
        );
        let error = proc
            .run()
            .await
            .expect_err("zero-budget process must reject guest execution");
        assert!(format!("{error:#}").contains("one-shot total fuel authority exhausted"));
    }

    #[tokio::test]
    async fn nonzero_start_trap_is_reported_by_run_after_preparation() {
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let bytecode =
            wat::parse_str(P3_TRAPPING_START_COMMAND).expect("parse P3 trapping-start component");
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );

        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(1_000, 1_000, 0))
            .build()
            .await
            .expect("preparation must not execute the trapping start function");
        assert_eq!(proc.store.get_fuel().expect("read prepared Store fuel"), 0);

        let error = proc
            .run()
            .await
            .expect_err("executable instantiation must report the start trap");
        let message = format!("{error:#}");
        assert!(
            message.contains("command!start") && message.contains("`unreachable` instruction"),
            "unexpected start-function error: {message}"
        );
        assert!(!message.contains("one-shot total fuel authority exhausted"));
    }

    #[tokio::test]
    async fn start_function_settles_at_refill_and_successful_instantiation() {
        const TOTAL_BUDGET: u64 = 25_000;
        const EPOCH_BUDGET: u64 = 12_500;

        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let metrics = runtime_engine.fuel_metrics();
        let bytecode =
            wat::parse_str(P3_COUNTED_START_COMMAND).expect("parse P3 counted-start component");
        let observer = FuelObserver::default();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let mut proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(TOTAL_BUDGET, EPOCH_BUDGET, 0))
            .with_fuel_observer(observer.clone())
            .build()
            .await
            .expect("build counted-start component");
        assert_eq!(
            proc.store.get_fuel().expect("read prepared Store fuel"),
            0,
            "construction installed executable fuel before Proc::run"
        );

        let mut run = Box::pin(proc.run_borrowed());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                result = &mut run => panic!(
                    "start function completed before its first epoch boundary: {result:?}"
                ),
                () = async {
                    loop {
                        if !observer.updates().is_empty() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
        })
        .await
        .expect("start function did not reach its first epoch boundary");
        let first_updates = observer.updates();
        assert_eq!(
            first_updates.len(),
            1,
            "start function did not use the normal fuel hook: {first_updates:?}"
        );
        assert_eq!(first_updates[0].decision, FuelDecision::Suspend);
        assert_eq!(
            metrics.snapshot().oneshot,
            crate::metrics::FuelDecisionSnapshot {
                grant: 1,
                suspend: 1,
                exhausted: 0,
            }
        );
        assert_eq!(
            metrics.snapshot().oneshot_settled_units,
            first_updates[0].consumed
        );
        assert!(first_updates[0].consumed >= EPOCH_BUDGET);
        assert!(
            observer.slice_boundaries.load(Ordering::Relaxed) >= 2,
            "non-multiple startup authority did not require an intermediate refill"
        );

        publisher.tick();
        tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("counted start function timed out after the next epoch")
            .expect("counted-start command failed");

        assert_eq!(
            metrics.snapshot().oneshot,
            crate::metrics::FuelDecisionSnapshot {
                grant: 3,
                suspend: 1,
                exhausted: 0,
            },
            "initial, resumed, and post-instantiation grants must reach the collector"
        );

        let updates = observer.updates();
        assert_eq!(
            updates.len(),
            2,
            "successful instantiation did not settle remaining start work: {updates:?}"
        );
        assert!(updates[1].consumed > 0, "start tail was not charged");
        let consumed: u64 = updates.iter().map(|update| update.consumed).sum();
        // The command entry, result constant and task-return call add three
        // units after the post-instantiation grant.
        assert_eq!(metrics.snapshot().oneshot_settled_units, consumed);
        assert_eq!(proc.terminal_fuel(), Some(TerminalFuel::LowerBound(3)));
        assert!(consumed > EPOCH_BUDGET, "start work was under-counted");
        assert!(
            consumed < TOTAL_BUDGET,
            "start work exhausted total authority"
        );
        let expected_total_remaining = TOTAL_BUDGET - consumed;
        let expected_epoch_remaining = EPOCH_BUDGET - updates[1].consumed;
        assert_eq!(
            updates[1].decision,
            FuelDecision::Grant(expected_total_remaining.min(expected_epoch_remaining)),
            "start work did not reduce the next executable grant: {updates:?}"
        );
    }

    #[tokio::test]
    async fn start_function_can_exhaust_total_authority_during_instantiation() {
        const TOTAL_BUDGET: u64 = 1_000;

        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let bytecode =
            wat::parse_str(P3_COUNTED_START_COMMAND).expect("parse P3 counted-start component");
        let observer = FuelObserver::default();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(TOTAL_BUDGET, 10_000, 0))
            .with_fuel_observer(observer.clone())
            .build()
            .await
            .expect("build counted-start component");

        let error = proc
            .run()
            .await
            .expect_err("start function must exhaust its total authority");
        let message = format!("{error:#}");
        assert!(message.contains("one-shot total fuel authority exhausted"));
        assert!(!message.contains("all fuel consumed by WebAssembly"));

        let updates = observer.updates();
        assert_eq!(updates.len(), 1, "unexpected startup trace: {updates:?}");
        assert!(updates[0].consumed >= TOTAL_BUDGET);
        assert!(updates[0].consumed <= TOTAL_BUDGET + 4);
        assert_eq!(updates[0].decision, FuelDecision::Exhausted);
    }

    #[tokio::test]
    async fn byte_loaded_filesystem_uses_private_empty_root_and_cleans_scratch() {
        let (resources, scope, owner, finalizer, completion) =
            FilesystemOwnership::test().into_parts();
        let setup = resources
            .host()
            .try_cleanup_transaction(resources.try_logical_io().unwrap(), &[&scope])
            .unwrap();
        let filesystem =
            configure_process_filesystem(WasiCtxBuilder::new(), None, resources, scope, setup)
                .expect("configure byte-loaded roots");
        let root_path = filesystem
            .image_root_path
            .as_ref()
            .expect("byte-loaded process owns an empty image root");
        assert!(
            std::fs::read_dir(root_path)
                .expect("read private root")
                .next()
                .is_none(),
            "byte-loaded image root must contain no host or FHS files"
        );
        let root_path = root_path.to_owned();
        let scratch_path = filesystem.scratch_path;
        assert_ne!(root_path, scratch_path);
        std::fs::write(scratch_path.join("marker"), b"private").expect("write scratch marker");

        drop(owner);
        assert_eq!(finalizer.run().await, Ok(()));
        assert_eq!(completion.wait().await, Ok(()));
        assert!(!root_path.exists(), "private empty root must be cleaned up");
        assert!(
            !scratch_path.exists(),
            "private /tmp must be cleaned up on process-state drop"
        );
    }

    #[tokio::test]
    async fn image_backed_filesystem_retains_cid_tree_root_and_private_scratch() {
        let staging = tempfile::tempdir().expect("image staging");
        let root_cid = "bafkreibm6jg3ux5quy7flfgn5gmxk5ubm6yur3apcu3to3d6tmjzptm2ye";
        let (resources, scope, owner, finalizer, completion) =
            FilesystemOwnership::test().into_parts();
        let tree = Arc::new(crate::vfs::CidTree::new(
            ipfs::cid_identity::parse_cid(root_cid).unwrap(),
            ipfs::HttpClient::new("http://127.0.0.1:1".to_string()),
            staging.path().to_path_buf(),
            Arc::clone(resources.host()),
            scope.clone(),
        ));
        let setup = resources
            .host()
            .try_cleanup_transaction(resources.try_logical_io().unwrap(), &[&scope])
            .unwrap();
        let filesystem = configure_process_filesystem(
            WasiCtxBuilder::new(),
            Some(tree.staging_dir().to_owned()),
            resources,
            scope,
            setup,
        )
        .expect("configure image-backed roots");

        assert!(
            filesystem.image_root_path.is_none(),
            "image-backed cells must not be replaced by the byte-loaded empty root"
        );
        assert_eq!(
            *tree.root_cid(),
            ipfs::cid_identity::parse_cid(root_cid).unwrap()
        );
        assert_eq!(tree.staging_dir(), staging.path());
        assert_ne!(filesystem.scratch_path, tree.staging_dir());
        let scratch_path = filesystem.scratch_path;
        drop(owner);
        assert_eq!(finalizer.run().await, Ok(()));
        assert_eq!(completion.wait().await, Ok(()));
        assert!(!scratch_path.exists());
    }

    #[tokio::test]
    async fn test_data_stream_handles_take_host_split() {
        let (_builder, mut handles) = Builder::ordinary(
            Program::Bytes(vec![0]),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );

        let split = handles.take_host_split();
        assert!(split.is_some());

        // Second take returns None
        let split2 = handles.take_host_split();
        assert!(split2.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn busy_looping_component_can_be_aborted_within_a_bound() {
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let mut proc = builder
            .with_runtime_engine(runtime_engine.clone())
            .build()
            .await
            .expect("build P3 spinning component");

        // Observe an engine epoch deadline before cancelling the running task.
        let epoch_observed = Arc::new(AtomicBool::new(false));
        let callback_observed = Arc::clone(&epoch_observed);
        proc.store.epoch_deadline_callback(move |_context| {
            callback_observed.store(true, Ordering::Release);
            Ok(wasmtime::UpdateDeadline::Yield(1))
        });
        proc.store.set_epoch_deadline(1);

        let mut proc_task = tokio::spawn(async move { proc.run().await });
        let _ticker = EpochTicker::start(Arc::clone(&engine));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !epoch_observed.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("P3 spinning guest did not reach an epoch interruption");

        assert!(
            !proc_task.is_finished(),
            "P3 spinning guest exited before cancellation"
        );
        let started = std::time::Instant::now();
        proc_task.abort();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), &mut proc_task)
            .await
            .expect("P3 compute-bound cancellation exceeded timeout")
            .expect_err("aborted P3 process task must return JoinError");
        assert!(error.is_cancelled());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let noop = wat::parse_str(P3_NOOP_COMMAND).expect("parse P3 no-op component");
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(noop),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let healthy_proc = builder
            .with_runtime_engine(runtime_engine)
            .build()
            .await
            .expect("build second P3 component on shared Engine");
        tokio::time::timeout(std::time::Duration::from_secs(5), healthy_proc.run())
            .await
            .expect("second P3 component did not complete")
            .expect("second P3 component failed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn production_config_busy_loop_can_be_aborted_and_shared_engine_remains_healthy() {
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");
        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let fuel_observer = FuelObserver::default();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let proc = builder
            .with_runtime_engine(runtime_engine.clone())
            .with_fuel_observer(fuel_observer.clone())
            .build()
            .await
            .expect("build production-config P3 spinning component");

        let mut proc_task = tokio::spawn(async move { proc.run().await });
        fuel_observer.wait_for_slice_boundaries(20).await;
        for expected_ticks in 1..=20 {
            publisher.tick();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while fuel_observer.observations().len() < expected_ticks {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!("production epoch callback did not observe tick {expected_ticks}")
            });
            assert!(
                !proc_task.is_finished(),
                "scheduled P3 guest terminated after epoch tick {expected_ticks}"
            );
        }
        if proc_task.is_finished() {
            let result = (&mut proc_task)
                .await
                .expect("production-config P3 task panicked");
            panic!("production-config P3 spinning guest exited before cancellation: {result:?}");
        }

        let started = std::time::Instant::now();
        proc_task.abort();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), &mut proc_task)
            .await
            .expect("production-config P3 cancellation exceeded timeout")
            .expect_err("aborted production-config P3 task must return JoinError");
        assert!(error.is_cancelled());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let noop = wat::parse_str(P3_NOOP_COMMAND).expect("parse P3 no-op component");
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(noop),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let healthy_proc = builder
            .with_runtime_engine(runtime_engine)
            .build()
            .await
            .expect("build healthy P3 component on shared Engine");
        tokio::time::timeout(std::time::Duration::from_secs(5), healthy_proc.run())
            .await
            .expect("healthy P3 component did not complete")
            .expect("healthy P3 component failed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oneshot_compute_suspends_across_epochs_then_exhausts_explicitly() {
        const TOTAL_BUDGET: u64 = 25_000;
        const MAX_PER_EPOCH: u64 = 10_000;
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");
        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let observer = FuelObserver::default();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(TOTAL_BUDGET, MAX_PER_EPOCH, 0))
            .with_fuel_observer(observer.clone())
            .build()
            .await
            .expect("build one-shot P3 spinning component");

        let polls = Arc::new(AtomicUsize::new(0));
        let mut task = tokio::spawn(PollCounter {
            future: Box::pin(proc.run()),
            polls: Arc::clone(&polls),
        });
        observer.wait_for_decision(FuelDecision::Suspend, 1).await;
        assert!(
            !task.is_finished(),
            "one-shot Cell terminated at epoch limit"
        );
        tokio::task::yield_now().await;
        let suspended_polls = polls.load(Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            polls.load(Ordering::Relaxed),
            suspended_polls,
            "suspended Proc::run future was hot-polled"
        );

        publisher.tick();
        observer.wait_for_decision(FuelDecision::Suspend, 2).await;
        assert!(
            !task.is_finished(),
            "one-shot Cell terminated after one resume"
        );

        publisher.tick();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
            .await
            .expect("one-shot Cell did not terminate at total exhaustion")
            .expect("one-shot process task panicked")
            .expect_err("one-shot Cell must terminate at total exhaustion");
        let message = format!("{error:#}");
        assert!(
            message.contains("one-shot total fuel authority exhausted"),
            "unexpected terminal error: {message}"
        );
        assert!(!message.contains("all fuel consumed by WebAssembly"));

        let terminal_updates: Vec<_> = observer
            .updates()
            .into_iter()
            .filter(|update| {
                matches!(
                    update.decision,
                    FuelDecision::Suspend | FuelDecision::Exhausted
                )
            })
            .collect();
        assert_eq!(
            terminal_updates
                .iter()
                .map(|update| update.decision)
                .collect::<Vec<_>>(),
            vec![
                FuelDecision::Suspend,
                FuelDecision::Suspend,
                FuelDecision::Exhausted
            ]
        );
        assert!(terminal_updates[0].consumed >= MAX_PER_EPOCH);
        assert!(terminal_updates[0].consumed <= MAX_PER_EPOCH + 4);
        assert!(terminal_updates[1].consumed >= MAX_PER_EPOCH);
        assert!(terminal_updates[1].consumed <= MAX_PER_EPOCH + 4);
        let cumulative_consumption: u64 =
            terminal_updates.iter().map(|update| update.consumed).sum();
        assert!(cumulative_consumption >= TOTAL_BUDGET);
        assert!(cumulative_consumption <= TOTAL_BUDGET + 4);
    }

    #[tokio::test]
    async fn host_call_heavy_oneshot_does_not_refill_before_epoch_wake() {
        let (runtime_engine, mut publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let engine = runtime_engine.engine();
        let module = wasmtime::Module::new(
            &engine,
            r#"
                (module
                    (import "host" "ping" (func $ping))
                    (func (export "run")
                        (loop $again
                            call $ping
                            br $again)))
            "#,
        )
        .expect("host-call-heavy module");
        let mut linker = wasmtime::Linker::new(&engine);
        linker
            .func_wrap("host", "ping", || {})
            .expect("link ready host call");

        let scheduler = FuelScheduler::new_oneshot(25_000, 10_000, 0);
        let observer = FuelObserver::default();
        let mut store = Store::new(
            &engine,
            component_test_state_with_runtime(scheduler, Some(observer.clone()), &runtime_engine),
        );
        install_fuel_slice(&mut store.as_context_mut(), 10_000).expect("initial host-call fuel");
        install_epoch_fuel_callback(&mut store);
        install_fuel_hooks(&mut store);
        store.set_epoch_deadline(1);
        let instance = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate host-call-heavy module");
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .expect("run export");
        let mut call = Box::pin(run.call_async(&mut store, ()));

        for occurrence in 1..=2 {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut call)
                    .await
                    .is_err(),
                "host-call-heavy one-shot did not suspend in epoch {occurrence}"
            );
            assert_eq!(
                observer
                    .decisions
                    .lock()
                    .expect("fuel decision lock")
                    .iter()
                    .filter(|decision| **decision == FuelDecision::Suspend)
                    .count(),
                occurrence,
                "same-epoch host returns granted new authority"
            );
            publisher.tick();
        }

        let error = tokio::time::timeout(std::time::Duration::from_secs(5), &mut call)
            .await
            .expect("host-call-heavy one-shot did not reach total exhaustion")
            .expect_err("host-call-heavy one-shot must exhaust total authority");
        let message = format!("{error:#}");
        assert!(message.contains("one-shot total fuel authority exhausted"));
        assert!(!message.contains("all fuel consumed by WebAssembly"));
        drop(call);
        assert_eq!(store.data().fuel_scheduler.total_remaining, Some(0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn suspended_oneshot_terminates_when_epoch_clock_closes() {
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");
        let (runtime_engine, publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let observer = FuelObserver::default();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(25_000, 10_000, 0))
            .with_fuel_observer(observer.clone())
            .build()
            .await
            .expect("build one-shot P3 spinning component");

        let mut task = tokio::spawn(async move { proc.run().await });
        observer.wait_for_decision(FuelDecision::Suspend, 1).await;
        drop(publisher);
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
            .await
            .expect("Cell remained suspended after epoch clock closed")
            .expect("one-shot process task panicked")
            .expect_err("closed epoch clock must terminate the Cell");
        assert!(
            format!("{error:#}").contains("epoch clock closed while one-shot Cell was suspended")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn suspended_oneshot_store_drops_on_task_cancellation() {
        let bytecode = wat::parse_str(include_str!(
            "../../../tests/fixtures/spinning-component.wat"
        ))
        .expect("parse P3 spinning component fixture");
        let (runtime_engine, _publisher) =
            crate::engine::runtime_engine().expect("component runtime engine");
        let observer = FuelObserver::default();
        let (builder, _handles) = Builder::ordinary(
            Program::Bytes(bytecode),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::sink(),
            FilesystemOwnership::test(),
        );
        let proc = builder
            .with_runtime_engine(runtime_engine)
            .with_fuel_scheduler(FuelScheduler::new_oneshot(25_000, 10_000, 0))
            .with_fuel_observer(observer.clone())
            .build()
            .await
            .expect("build one-shot P3 spinning component");

        let mut task = tokio::spawn(async move { proc.run().await });
        observer.wait_for_decision(FuelDecision::Suspend, 1).await;
        task.abort();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
            .await
            .expect("suspended Cell cancellation exceeded timeout")
            .expect_err("aborted suspended Cell must return JoinError");
        assert!(error.is_cancelled());
    }

    /// Test-local ledger values, independent of the aggregate collector.
    fn oneshot_ledgers(scheduler: &FuelScheduler) -> (u64, u64) {
        (
            scheduler.total_remaining.expect("one-shot total ledger"),
            scheduler.epoch_remaining.expect("one-shot epoch ledger"),
        )
    }

    #[test]
    fn fuel_conservation_physical_settlement_saturates_each_ledger_once() {
        // total, epoch, grant, physical consumption, remaining ledgers, decision.
        for (total, epoch, grant, consumed, after, decision) in [
            (
                25_000,
                10_000,
                10_000,
                0,
                (25_000, 10_000),
                FuelDecision::Grant(10_000),
            ),
            (
                25_000,
                10_000,
                10_000,
                4_000,
                (21_000, 6_000),
                FuelDecision::Grant(6_000),
            ),
            (
                25_000,
                10_000,
                10_000,
                10_000,
                (15_000, 0),
                FuelDecision::Suspend,
            ),
            (
                25_000,
                10_000,
                10_000,
                10_100,
                (14_900, 0),
                FuelDecision::Suspend,
            ),
            (
                1_337,
                10_000,
                1_337,
                1_437,
                (0, 8_563),
                FuelDecision::Exhausted,
            ),
            (1_337, 1_337, 1_337, 1_437, (0, 0), FuelDecision::Exhausted),
        ] {
            let mut scheduler = FuelScheduler::new_oneshot(total, epoch, 0);
            let before = oneshot_ledgers(&scheduler);
            assert_eq!(before, (total, epoch));
            assert_eq!(scheduler.current_decision(), FuelDecision::Grant(grant));
            let slice = scheduler.install_authority_grant(grant);
            assert_eq!(slice.physical(), grant + YIELD_RESERVE);
            assert_eq!(
                oneshot_ledgers(&scheduler),
                before,
                "installation debited authority"
            );

            let remaining = slice.physical() - consumed;
            let update = scheduler.settle_and_decide(remaining);
            assert_eq!(update.consumed, consumed);
            assert_eq!(oneshot_ledgers(&scheduler), after);
            assert_eq!(before.0 - after.0, consumed.min(before.0));
            assert_eq!(before.1 - after.1, consumed.min(before.1));
            assert_eq!(update.decision, decision);
            assert!(scheduler.live_slice.is_none());

            // Later samples have no installation to charge, even when they differ.
            let repeated = scheduler.settle_and_decide(remaining - 1);
            assert_eq!(repeated.consumed, 0);
            assert_eq!(oneshot_ledgers(&scheduler), after);
        }
    }

    #[test]
    fn fuel_conservation_partial_grants_and_epoch_reset_preserve_total() {
        let mut scheduler = FuelScheduler::new_oneshot(11_337, 10_000, 0);
        assert_eq!(oneshot_ledgers(&scheduler), (11_337, 10_000));
        scheduler.install_authority_grant(10_000);
        let update = scheduler.settle_and_decide(YIELD_RESERVE + 6_000);
        assert_eq!(update.consumed, 4_000);
        assert_eq!(oneshot_ledgers(&scheduler), (7_337, 6_000));
        assert_eq!(update.decision, FuelDecision::Grant(6_000));
        assert!(6_000 < scheduler.quantum);
        scheduler.install_authority_grant(6_000);
        assert_eq!(oneshot_ledgers(&scheduler), (7_337, 6_000));
        let update = scheduler.settle_and_decide(YIELD_RESERVE);
        assert_eq!(update.consumed, 6_000);
        assert_eq!(oneshot_ledgers(&scheduler), (1_337, 0));
        assert_eq!(update.decision, FuelDecision::Suspend);
        scheduler.open_epoch();
        assert_eq!(oneshot_ledgers(&scheduler), (1_337, 10_000));
        assert_eq!(scheduler.current_decision(), FuelDecision::Grant(1_337));
        assert!(1_337 < scheduler.quantum);
        scheduler.install_authority_grant(1_337);
        let update = scheduler.settle_and_decide(YIELD_RESERVE);
        assert_eq!(update.consumed, 1_337);
        assert_eq!(oneshot_ledgers(&scheduler), (0, 8_663));
        assert_eq!(update.decision, FuelDecision::Exhausted);
        scheduler.open_epoch();
        assert_eq!(oneshot_ledgers(&scheduler), (0, 10_000));
        assert_eq!(scheduler.current_decision(), FuelDecision::Exhausted);
    }

    #[tokio::test]
    async fn fuel_settlement_coalesced_epochs_record_old_consumption_before_new_grant() {
        let (runtime, mut publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let mut store = fuel_metrics_store(&runtime, FuelScheduler::new_oneshot(25_000, 10_000, 0));
        let before = oneshot_ledgers(&store.data().fuel_scheduler);
        install_fuel_slice(&mut store.as_context_mut(), 10_000).unwrap();
        assert_eq!(oneshot_ledgers(&store.data().fuel_scheduler), before);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
        store.set_fuel(YIELD_RESERVE - 100).unwrap();
        for _ in 0..3 {
            publisher.tick();
        }
        assert_eq!(oneshot_ledgers(&store.data().fuel_scheduler), before);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
        settle_and_apply_fuel_boundary(
            &mut store.as_context_mut(),
            YIELD_RESERVE - 100,
            FuelBoundary::Slice,
        )
        .await
        .unwrap();
        assert_eq!(store.data().opened_epoch, 3);
        assert_eq!(
            oneshot_ledgers(&store.data().fuel_scheduler),
            (14_900, 10_000)
        );
        assert_eq!(
            store
                .data()
                .fuel_scheduler
                .live_slice
                .unwrap()
                .authority
                .get(),
            10_000
        );
        let settled = metrics.snapshot();
        assert_eq!(settled.oneshot_settled_units, 10_100);
        assert_eq!(settled.scheduled_settled_units, 0);
        assert_eq!(
            settled.oneshot.suspend, 0,
            "new epoch supersedes provisional suspension"
        );
        assert_eq!(settled.oneshot.grant, 2);
        assert_eq!(store.data_mut().open_latest_epoch(), None);
        let remaining = store.get_fuel().unwrap();
        settle_and_apply_fuel_boundary(&mut store.as_context_mut(), remaining, FuelBoundary::Slice)
            .await
            .unwrap();
        assert_eq!(
            oneshot_ledgers(&store.data().fuel_scheduler),
            (14_900, 10_000)
        );
        assert_eq!(metrics.snapshot().oneshot_settled_units, 10_100);
        drop(store);
        drop(runtime);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 10_100);
    }

    #[tokio::test]
    async fn fuel_settlement_wait_cancellation_and_closed_clock_preserve_debits() {
        for close_clock in [false, true] {
            let (runtime, publisher) = crate::engine::runtime_engine().unwrap();
            let metrics = runtime.fuel_metrics();
            let mut store =
                fuel_metrics_store(&runtime, FuelScheduler::new_oneshot(25_000, 10_000, 0));
            install_fuel_slice(&mut store.as_context_mut(), 10_000).unwrap();
            assert_eq!(
                oneshot_ledgers(&store.data().fuel_scheduler),
                (25_000, 10_000)
            );
            store.set_fuel(YIELD_RESERVE).unwrap();
            {
                let mut context = store.as_context_mut();
                let mut settlement = Box::pin(settle_and_apply_fuel_boundary(
                    &mut context,
                    YIELD_RESERVE,
                    FuelBoundary::Slice,
                ));
                for _ in 0..4 {
                    assert!(fuel_metrics_poll(settlement.as_mut()).is_pending());
                    assert_eq!(metrics.snapshot().oneshot_settled_units, 10_000);
                }
                if close_clock {
                    drop(publisher);
                    let error = settlement
                        .await
                        .expect_err("closed clock must reject resumption");
                    assert!(error.to_string().contains("epoch clock closed"));
                } else {
                    // Dropping this suspended future models cancellation before a new grant.
                    drop(settlement);
                    drop(publisher);
                }
            }
            assert_eq!(oneshot_ledgers(&store.data().fuel_scheduler), (15_000, 0));
            assert_eq!(
                store.data().fuel_scheduler.current_decision(),
                FuelDecision::Suspend
            );
            assert!(store.data().fuel_scheduler.live_slice.is_none());
            let settled = metrics.snapshot();
            assert_eq!(settled.oneshot_settled_units, 10_000);
            assert_eq!(settled.oneshot.grant, 1);
            assert_eq!(settled.oneshot.exhausted, 0);
            drop(store);
            drop(runtime);
            assert_eq!(metrics.snapshot(), settled);
        }
    }

    #[tokio::test]
    async fn fuel_settlement_intermediate_yields_and_unsettled_drop_do_not_record() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let mut store = fuel_metrics_store(&runtime, FuelScheduler::new(25_000));
        install_fuel_slice(&mut store.as_context_mut(), 25_000).unwrap();
        store.set_fuel(YIELD_RESERVE + 15_000).unwrap();
        on_fuel_refill(store.as_context_mut()).await.unwrap();
        assert_eq!(metrics.snapshot().scheduled.grant, 1);
        assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
        store.set_fuel(YIELD_RESERVE).unwrap();
        on_fuel_refill(store.as_context_mut()).await.unwrap();
        // The committed settlement remains local until publication or Drop.
        assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
        for _ in 0..3 {
            observe_call(store.as_context_mut(), CallHook::ReturningFromHost).unwrap();
            assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
        }
        // Execute a returning function below the next settlement boundary.
        // Its physical tail remains observable in the Store after return.
        store.set_epoch_deadline(1);
        install_fuel_hooks(&mut store);
        let module = wasmtime::Module::new(
            &runtime.engine(),
            "(module (func (export \"run\") (result i32) i32.const 7))",
        )
        .unwrap();
        let instance = wasmtime::Linker::new(&runtime.engine())
            .instantiate_async(&mut store, &module)
            .await
            .unwrap();
        let run = instance
            .get_typed_func::<(), i32>(&mut store, "run")
            .unwrap();
        let physical = store.get_fuel().unwrap();
        assert_eq!(run.call_async(&mut store, ()).await.unwrap(), 7);
        let remaining = store.get_fuel().unwrap();
        assert!(
            remaining < physical,
            "returning function did not consume physical fuel"
        );
        assert!(store
            .data()
            .fuel_scheduler
            .live_slice
            .is_some_and(|slice| slice.consumed(remaining) > 0));
        drop(store);
        drop(runtime);
        assert_eq!(metrics.snapshot().scheduled_settled_units, 25_000);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
    }

    #[tokio::test]
    async fn fuel_settlement_terminal_overshoot_counts_physical_units_not_capped_debit() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let mut store = fuel_metrics_store(&runtime, FuelScheduler::new_oneshot(1_337, 1_337, 0));
        install_fuel_slice(&mut store.as_context_mut(), 1_337).unwrap();
        let before = oneshot_ledgers(&store.data().fuel_scheduler);
        assert_eq!(before, (1_337, 1_337));
        store.set_fuel(YIELD_RESERVE - 100).unwrap();
        let error = settle_and_apply_fuel_boundary(
            &mut store.as_context_mut(),
            YIELD_RESERVE - 100,
            FuelBoundary::Slice,
        )
        .await
        .expect_err("overshoot exhausts total authority");
        assert!(error
            .to_string()
            .contains("one-shot total fuel authority exhausted"));
        assert_eq!(oneshot_ledgers(&store.data().fuel_scheduler), (0, 0));
        assert_eq!(metrics.snapshot().oneshot_settled_units, 1_437);
        assert_eq!(metrics.snapshot().oneshot.exhausted, 1);
        let settled = metrics.snapshot();
        drop(store);
        assert_eq!(metrics.snapshot(), settled);
    }

    #[tokio::test]
    async fn fuel_settlement_failed_grant_application_keeps_recorded_consumption() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let mut config = wasmtime::Config::new();
        config.consume_fuel(false);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let mut scheduler = FuelScheduler::new_oneshot(25_000, 10_000, 0);
        // Controlled pre-settlement state. This engine rejects the subsequent
        // grant, allowing the test to isolate settlement from application.
        scheduler.install_authority_grant(10_000);
        let mut store = Store::new(
            &engine,
            component_test_state_with_runtime(scheduler, None, &runtime),
        );
        assert_eq!(
            oneshot_ledgers(&store.data().fuel_scheduler),
            (25_000, 10_000)
        );
        let error = settle_and_apply_fuel_boundary(
            &mut store.as_context_mut(),
            YIELD_RESERVE + 9_000,
            FuelBoundary::Slice,
        )
        .await
        .expect_err("disabled fuel rejects the next grant");
        assert!(error.to_string().contains("fuel is not configured"));
        assert_eq!(
            oneshot_ledgers(&store.data().fuel_scheduler),
            (24_000, 9_000)
        );
        assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
        assert_eq!(metrics.snapshot().oneshot.grant, 0);
        drop(store);
        assert_eq!(metrics.snapshot().oneshot_settled_units, 1_000);
        assert_eq!(metrics.snapshot().oneshot.grant, 0);
    }

    #[tokio::test]
    async fn fuel_settlement_zero_budget_and_start_trap_do_not_fabricate_consumption() {
        for total in [0, 1_000] {
            let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
            let metrics = runtime.fuel_metrics();
            let proc = fuel_metrics_process(
                runtime,
                FuelScheduler::new_oneshot(total, 10_000, 0),
                P3_TRAPPING_START_COMMAND,
                FuelObserver::default(),
            )
            .await;
            assert_eq!(
                oneshot_ledgers(&proc.store.data().fuel_scheduler),
                (total, 10_000)
            );
            assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
            let error = proc
                .run()
                .await
                .expect_err("zero budget or start trap must terminate");
            let message = format!("{error:#}");
            if total == 0 {
                assert!(message.contains("one-shot total fuel authority exhausted"));
                assert!(!message.contains("unreachable"));
            } else {
                assert!(message.contains("unreachable"));
            }
            assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
        }
    }

    // =========================================================================
    // FuelScheduler oneshot / fuel-policy tests
    // =========================================================================

    #[test]
    fn bounded_executor_intersects_legacy_authority_after_fixed_quantum_normalization() {
        let limits = FuelLimits {
            lifetime: Some(9),
            per_epoch: NonZeroU64::new(2),
        };
        for (total, max, min, desired, lifetime, epoch) in [
            (8, 3, 3, 3, 8, 2),
            (100, 1, u64::MAX, 1, 9, 1),
            (0, 0, 0, INITIAL_FUEL, 0, 2),
            (u64::MAX, u64::MAX, u64::MAX, MAX_FUEL, 9, 2),
        ] {
            let scheduler = limits.oneshot(total, max, min);
            assert_eq!(scheduler.quantum(), desired);
            assert_eq!(scheduler.total_remaining, Some(lifetime));
            assert_eq!(scheduler.epoch_limit, Some(epoch));
            assert_eq!(
                scheduler.available_grant(),
                desired.min(lifetime).min(epoch)
            );
        }
    }

    #[test]
    fn independent_limits_clamp_grants_and_only_epoch_authority_renews() {
        use FuelDecision::{Exhausted, Grant, Suspend};
        // For each configuration, spend the first grant, then open an epoch.
        for (lifetime, epoch, initial, after_spend, after_renewal) in [
            (None, None, 8, Grant(8), Grant(8)),
            (Some(11), None, 8, Grant(3), Grant(3)),
            (None, Some(5), 5, Suspend, Grant(5)),
            (Some(11), Some(5), 5, Suspend, Grant(5)),
            (Some(5), Some(5), 5, Exhausted, Exhausted),
            (Some(1), None, 1, Exhausted, Exhausted),
        ] {
            let mut scheduler = FuelScheduler::with_limits(
                8,
                lifetime,
                epoch.map(|cap| NonZeroU64::new(cap).unwrap()),
            );
            assert_eq!(scheduler.quantum(), 8);
            assert_eq!(scheduler.initial_grant(), initial);
            let update = scheduler.settle_and_decide(YIELD_RESERVE);
            assert_eq!(update.consumed, initial);
            assert_eq!(update.decision, after_spend);
            assert_eq!(scheduler.quantum(), 8);
            let remaining = lifetime.map(|cap| cap - initial);
            assert_eq!(scheduler.total_remaining, remaining);
            assert_eq!(scheduler.epoch_remaining, epoch.map(|cap| cap - initial));
            scheduler.open_epoch();
            assert_eq!(scheduler.current_decision(), after_renewal);
            assert_eq!(scheduler.total_remaining, remaining);
            assert_eq!(scheduler.epoch_remaining, epoch);
        }
    }

    #[test]
    fn limits_preserve_zero_lifetime_and_full_width_finite_balances() {
        for epoch in [None, Some(NonZeroU64::MAX)] {
            let mut empty = FuelScheduler::with_limits(INITIAL_FUEL, Some(0), epoch);
            assert_eq!(empty.current_decision(), FuelDecision::Exhausted);
            empty.open_epoch();
            assert_eq!(empty.current_decision(), FuelDecision::Exhausted);
        }
        let mut scheduler = FuelScheduler::with_limits(1, Some(u64::MAX), Some(NonZeroU64::MAX));
        assert_eq!(scheduler.initial_grant(), 1);
        scheduler.settle_and_decide(YIELD_RESERVE);
        assert_eq!(scheduler.total_remaining, Some(u64::MAX - 1));
        assert_eq!(scheduler.epoch_remaining, Some(u64::MAX - 1));
    }

    #[tokio::test]
    async fn oneshot_fuel_prepared_store_defers_bounded_grant_until_run() {
        for (total_budget, max_per_epoch, expected_grant) in [
            (1, 10_000, 1_u64),
            (9_999, 10_000, 9_999),
            (10_000, 10_000, 10_000),
            (25_000, 10_000, 10_000),
        ] {
            let (runtime_engine, _publisher) =
                crate::engine::runtime_engine().expect("component runtime engine");
            let bytecode = wat::parse_str(P3_NOOP_COMMAND).expect("parse P3 no-op component");
            let (builder, _handles) = Builder::ordinary(
                Program::Bytes(bytecode),
                tokio::io::empty(),
                tokio::io::sink(),
                tokio::io::sink(),
                FilesystemOwnership::test(),
            );
            let proc = builder
                .with_runtime_engine(runtime_engine)
                .with_fuel_scheduler(FuelScheduler::new_oneshot(total_budget, max_per_epoch, 0))
                .build()
                .await
                .expect("build one-shot P3 component");

            assert_eq!(
                proc.store.get_fuel().expect("read prepared Store fuel"),
                0,
                "construction installed executable fuel: \
                 total_budget={total_budget}, max_per_epoch={max_per_epoch}"
            );
            assert_eq!(
                proc.store.data().fuel_scheduler.current_decision(),
                FuelDecision::Grant(expected_grant),
                "total_budget={total_budget}, max_per_epoch={max_per_epoch}"
            );
            assert!(proc.store.data().fuel_scheduler.live_slice.is_none());
        }
    }

    #[test]
    fn oneshot_fuel_small_epoch_limit_does_not_panic_or_overgrant() {
        let mut scheduler = FuelScheduler::new_oneshot(25_000, 5_000, 0);

        assert!(scheduler.settle_test_slice(0) <= 5_000);
    }

    #[test]
    fn oneshot_fuel_decision_distinguishes_suspend_from_total_exhaustion() {
        let mut scheduler = FuelScheduler::new_oneshot(25_000, 10_000, 0);
        assert_eq!(scheduler.current_decision(), FuelDecision::Grant(10_000));

        scheduler.install_authority_grant(10_000);
        let update = scheduler.settle_and_decide(YIELD_RESERVE);
        assert_eq!(update.consumed, 10_000);
        assert_eq!(update.decision, FuelDecision::Suspend);

        scheduler.open_epoch();
        assert_eq!(scheduler.current_decision(), FuelDecision::Grant(10_000));
        scheduler.install_authority_grant(10_000);
        let update = scheduler.settle_and_decide(YIELD_RESERVE);
        assert_eq!(update.decision, FuelDecision::Suspend);

        scheduler.open_epoch();
        assert_eq!(scheduler.current_decision(), FuelDecision::Grant(5_000));
        scheduler.install_authority_grant(5_000);
        let update = scheduler.settle_and_decide(YIELD_RESERVE);
        assert_eq!(update.decision, FuelDecision::Exhausted);
    }

    #[test]
    fn physical_fuel_plan_keeps_reserve_out_of_authority_ledgers() {
        let plan = FuelSlice::new(NonZeroU64::new(1_337).unwrap());
        assert_eq!(plan.authority.get(), 1_337);
        assert_eq!(plan.physical(), 2_361);
        assert_eq!(plan.initial_interval(YIELD_INTERVAL), 1_337);

        let mut scheduler = FuelScheduler::new_oneshot(1_337, 10_000, 0);
        scheduler.install_authority_grant(plan.authority.get());
        assert_eq!(scheduler.total_remaining, Some(1_337));
        assert_eq!(scheduler.epoch_remaining, Some(10_000));
    }

    #[test]
    fn inter_checkpoint_overshoot_is_charged_without_minting_authority() {
        let mut scheduler = FuelScheduler::new_oneshot(25_000, 10_000, 0);
        scheduler.install_authority_grant(10_000);

        let update = scheduler.settle_and_decide(YIELD_RESERVE - 100);
        assert_eq!(update.consumed, 10_100);
        assert_eq!(scheduler.total_remaining, Some(14_900));
        assert_eq!(scheduler.epoch_remaining, Some(0));
        assert_eq!(update.decision, FuelDecision::Suspend);
    }

    #[test]
    fn oneshot_fuel_retired_grants_share_the_total_ledger() {
        let mut scheduler = FuelScheduler::new_oneshot(25_000, 100_000, 0);
        assert_eq!(scheduler.initial_grant(), 25_000);

        let mut charged = 0;
        for consumed in [9_616, 9_616, 5_768] {
            let current_fuel = scheduler.live_slice.unwrap().physical() - YIELD_RESERVE - consumed;
            charged += consumed;
            let grant = scheduler.settle_test_slice(current_fuel);

            assert_eq!(scheduler.total_remaining, Some(25_000 - charged));
            assert_eq!(scheduler.epoch_remaining, Some(100_000 - charged));
            if grant > 0 {
                assert_eq!(
                    scheduler.live_slice.unwrap().physical(),
                    grant + YIELD_RESERVE
                );
            }
            assert!(grant <= 25_000 - charged);
        }

        assert_eq!(charged, 25_000);
        assert!(scheduler.live_slice.is_none());
        assert_eq!(scheduler.settle_test_slice(0), 0);
    }

    #[test]
    fn oneshot_fuel_epoch_limit_is_cumulative_and_resets_after_settlement() {
        let mut scheduler = FuelScheduler::new_oneshot(50_000, 10_000, 0);
        assert_eq!(scheduler.initial_grant(), 10_000);

        let grant = scheduler.settle_test_slice(6_000);
        assert_eq!(scheduler.total_remaining, Some(46_000));
        assert_eq!(scheduler.epoch_remaining, Some(6_000));
        assert!(grant <= 6_000);

        let grant = scheduler.settle_test_slice(0);
        assert_eq!(scheduler.total_remaining, Some(40_000));
        assert_eq!(scheduler.epoch_remaining, Some(0));
        assert_eq!(grant, 0);

        let grant = scheduler.on_flushed_epoch_boundary(0);
        assert_eq!(scheduler.total_remaining, Some(40_000));
        assert_eq!(scheduler.epoch_remaining, Some(10_000));
        assert_eq!(grant, 10_000);
    }

    #[test]
    fn oneshot_fuel_epoch_settlement_honors_the_final_partial_grant() {
        let mut scheduler = FuelScheduler::new_oneshot(21_337, 10_000, 0);
        assert_eq!(scheduler.initial_grant(), 10_000);

        assert_eq!(scheduler.on_flushed_epoch_boundary(0), 10_000);
        assert_eq!(scheduler.total_remaining, Some(11_337));
        assert_eq!(scheduler.on_flushed_epoch_boundary(0), 1_337);
        assert_eq!(scheduler.total_remaining, Some(1_337));
        assert_eq!(scheduler.on_flushed_epoch_boundary(0), 0);
        assert_eq!(scheduler.total_remaining, Some(0));
    }

    #[test]
    fn oneshot_fuel_exact_quantum_boundary_grants_zero_next() {
        let mut scheduler = FuelScheduler::new_oneshot(20_000, 10_000, 0);
        assert_eq!(scheduler.initial_grant(), 10_000);
        assert_eq!(scheduler.on_flushed_epoch_boundary(0), 10_000);
        assert_eq!(scheduler.on_flushed_epoch_boundary(0), 0);
        assert_eq!(scheduler.total_remaining, Some(0));
        assert!(scheduler.live_slice.is_none());
    }

    #[test]
    fn oneshot_fuel_epoch_tick_does_not_double_charge_a_retired_grant() {
        let mut scheduler = FuelScheduler::new_oneshot(50_000, 10_000, 0);
        assert_eq!(scheduler.initial_grant(), 10_000);

        assert_eq!(scheduler.settle_test_slice(6_000), 6_000);
        assert_eq!(scheduler.total_remaining, Some(46_000));
        assert_eq!(scheduler.on_flushed_epoch_boundary(6_000), 10_000);
        assert_eq!(scheduler.total_remaining, Some(46_000));
        assert_eq!(scheduler.epoch_remaining, Some(10_000));
    }

    #[test]
    fn oneshot_fuel_idle_installation_after_epoch_tick_charges_nothing() {
        let mut scheduler = FuelScheduler::new_oneshot(50_000, 10_000, 0);
        assert_eq!(scheduler.initial_grant(), 10_000);

        assert_eq!(scheduler.on_flushed_epoch_boundary(6_000), 10_000);
        assert_eq!(scheduler.total_remaining, Some(46_000));
        assert_eq!(scheduler.epoch_remaining, Some(10_000));

        assert_eq!(scheduler.settle_test_slice(10_000), 10_000);
        assert_eq!(scheduler.total_remaining, Some(46_000));
        assert_eq!(scheduler.epoch_remaining, Some(10_000));
    }

    #[test]
    fn legacy_limits_clamp_the_fixed_quantum_before_the_first_grant() {
        for (max, min, quantum, epoch) in [
            (0, 0, 1_000_000, 10_000_000),
            (0, 2_000_000, 2_000_000, 10_000_000),
            (5_000_000, 50_000, 1_000_000, 5_000_000),
            (5_000_000, 2_000_000, 2_000_000, 5_000_000),
            (5_000, 0, 5_000, 5_000),
            (500, 501, 500, 500),
            (u64::MAX, u64::MAX, 10_000_000, 10_000_000),
        ] {
            let mut scheduler = FuelScheduler::new_oneshot(u64::MAX, max, min);
            assert_eq!(scheduler.quantum(), quantum);
            assert_eq!(scheduler.initial_grant(), quantum);
            assert_eq!(scheduler.epoch_limit, Some(epoch));
            assert_eq!(scheduler.on_flushed_epoch_boundary(0), quantum);
            assert_eq!(scheduler.total_remaining, Some(u64::MAX - quantum));
            assert_eq!(scheduler.epoch_remaining, Some(epoch));
        }
    }

    #[test]
    fn explicit_quantum_stays_fixed_across_retirement_and_epoch_opening() {
        for requested in [1, 127, INITIAL_FUEL, u64::MAX] {
            let quantum = requested.min(MAX_FUEL);
            let mut scheduler = FuelScheduler::new(requested);
            assert_eq!(scheduler.initial_grant(), quantum);
            for remaining in [quantum, 0, quantum / 2] {
                assert_eq!(scheduler.settle_test_slice(remaining), quantum);
                assert_eq!(scheduler.on_flushed_epoch_boundary(remaining), quantum);
            }
        }
    }

    #[tokio::test]
    async fn retained_proc_rejects_entry_after_interrupted_guest_execution() {
        let (runtime, mut publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new_oneshot(1_000, 1_000, 0),
            P3_TRAPPING_START_COMMAND,
            FuelObserver::default(),
        )
        .await;
        assert!(format!("{:#}", proc.run_borrowed().await.unwrap_err()).contains("unreachable"));
        assert!(matches!(
            proc.terminal_fuel(),
            Some(TerminalFuel::LowerBound(_))
        ));
        assert!(proc.store.data().fuel_scheduler.live_slice.is_none());
        let grants = metrics.snapshot().oneshot.grant;
        publisher.tick();
        assert_proc_already_admitted(&mut proc);
        assert_eq!(metrics.snapshot().oneshot.grant, grants);
    }

    #[tokio::test]
    async fn dropping_a_started_proc_driver_retires_the_grant_and_blocks_reentry() {
        let (runtime, mut publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let observer = FuelObserver::default();
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new_oneshot(100_000, 100_000, 0),
            P3_PENDING_PUBLICATION_COMMAND,
            observer.clone(),
        )
        .await;
        {
            let mut run = std::pin::pin!(proc.run_borrowed());
            assert!(fuel_metrics_poll(run.as_mut()).is_pending());
            assert!(observer.updates().is_empty());
        }
        let evidence = proc.terminal_fuel();
        assert!(matches!(evidence, Some(TerminalFuel::LowerBound(_))));
        assert!(proc.store.data().fuel_scheduler.live_slice.is_none());
        let retired = metrics.snapshot();
        assert_eq!(retired.oneshot_settled_units, 0);
        publisher.tick();
        assert_proc_already_admitted(&mut proc);
        assert!(observer.updates().is_empty());
        assert_eq!(proc.terminal_fuel(), evidence);
        drop(proc);
        assert_eq!(metrics.snapshot(), retired);
    }

    #[tokio::test]
    async fn selected_command_error_survives_the_final_lifetime_debit() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        // Once task.return publishes the error, the straight-line tail can
        // spend the last authority before returning to the Store driver.
        let tail = "i32.const 1 drop ".repeat(12);
        let command = P3_NOOP_COMMAND
            .replace("i32.const 0", "i32.const 1")
            .replace("call $task-return", &format!("call $task-return {tail}"));
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new_oneshot(8, 100, 0),
            &command,
            FuelObserver::default(),
        )
        .await;
        let error = proc.run_borrowed().await.unwrap_err();
        assert_eq!(error.to_string(), "guest returned non-zero exit status");
        assert_proc_already_admitted(&mut proc);
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.oneshot.exhausted, 0);
        assert_eq!(snapshot.oneshot_settled_units, 15);
        assert!(matches!(
            proc.terminal_fuel(),
            Some(TerminalFuel::Exact(15))
        ));
        assert_eq!(proc.store.data().fuel_scheduler.total_remaining, Some(0));
    }

    const P3_WASI_EXIT_COMMAND: &str = r#"
        (component
          (import "wasi:cli/exit@0.3.0" (instance $exit
            (export "exit-with-code" (func (param "status-code" u8)))))
          (core func $exit (canon lower (func $exit "exit-with-code")))
          (core module $m
            (import "" "exit" (func $exit (param i32)))
            ;; START_HOOK
            (func $run (export "run")
              i32.const 5 i32.const 4 i32.add call $exit))
          (core instance $i (instantiate $m
            (with "" (instance (export "exit" (func $exit))))))
          (func $run async (result (result)) (canon lift (core func $i "run") async))
          (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))
    "#;

    #[tokio::test]
    async fn wasi_exit_from_start_consumes_admission_before_initialization() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let command = P3_WASI_EXIT_COMMAND.replace(";; START_HOOK", "(start $run)");
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new(INITIAL_FUEL),
            &command,
            FuelObserver::default(),
        )
        .await;
        {
            let mut run =
                std::pin::pin!(proc.run_status_borrowed(|| panic!("command initialized")));
            let Poll::Ready(result) = fuel_metrics_poll(run.as_mut()) else {
                panic!("WASI exit during instantiation must return on the first poll");
            };
            assert_eq!(result.unwrap(), 9);
        }
        assert!(matches!(proc.terminal_fuel(), Some(TerminalFuel::Exact(spent)) if spent > 0));
        assert_proc_already_admitted(&mut proc);
        let mut retry = std::pin::pin!(proc.run_borrowed());
        let Poll::Ready(Err(error)) = fuel_metrics_poll(retry.as_mut()) else {
            panic!("a spent Proc must reject run_borrowed on its first poll");
        };
        assert_eq!(error.to_string(), "Cell process already admitted");
    }

    #[tokio::test]
    async fn wasi_exit_publishes_status_at_epoch_excess_and_charges_the_last_grant() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let mut reference = fuel_metrics_process(
            runtime.clone(),
            FuelScheduler::new(INITIAL_FUEL),
            P3_WASI_EXIT_COMMAND,
            FuelObserver::default(),
        )
        .await;
        assert_eq!(reference.run_status_borrowed(|| {}).await.unwrap(), 9);
        assert_proc_already_admitted(&mut reference);
        let charged = runtime.fuel_metrics().snapshot().scheduled_settled_units;
        assert!(charged > 2);
        for lifetime in [None, Some(charged - 1)] {
            let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
            let metrics = runtime.fuel_metrics();
            let mut proc = fuel_metrics_process(
                runtime,
                FuelScheduler::with_limits(INITIAL_FUEL, lifetime, NonZeroU64::new(charged - 1)),
                P3_WASI_EXIT_COMMAND,
                FuelObserver::default(),
            )
            .await;
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                proc.run_status_borrowed(|| {}),
            )
            .await
            .expect("terminal WASI exit waited for an epoch");
            assert_eq!(result.unwrap(), 9);
            assert_proc_already_admitted(&mut proc);
            let snapshot = metrics.snapshot();
            assert_eq!(snapshot.oneshot_settled_units, charged);
            assert_eq!(proc.terminal_fuel(), Some(TerminalFuel::Exact(charged)));
            assert_eq!(snapshot.oneshot.exhausted, 0);
            assert_eq!(
                proc.store.data().fuel_scheduler.total_remaining,
                lifetime.map(|_| 0)
            );
            assert_eq!(proc.store.data().fuel_scheduler.epoch_remaining, Some(0));
        }
    }

    mod kernel_boot_tests {
        include!("proc_kernel_boot_tests.rs");
    }

    include!("proc_fuel_metrics_tests.rs");
    include!("proc_fuel_publication_tests.rs");
    include!("proc_fuel_inspector_tests.rs");
    include!("proc_handoff_tests.rs");
    mod setup_completion {
        include!("proc_setup_completion_tests.rs");
    }

    include!("proc_terminal_p3_tests.rs");
}
