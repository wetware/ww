//! Native issuance for a single registered policy generation.
//! No launcher, policy or guest can activate a grant through RPC.
use super::*;
use crate::registration_capnp::execution_ceiling;
use authority::{ExecutionAttempt, ExecutionIssuer, PendingExecution};
use cid::Cid;
use std::{
    cell::{Cell, OnceCell},
    collections::HashSet,
    rc::Rc,
};
use system_capnp::{execution_offer, executor, runtime};

// Provisional per-authorization retention bounds. Count successfully staged
// grants even when policy drops its RPC references before returning.
const MAX_PENDING_GRANTS: usize = 16;
const MAX_PENDING_BYTES: usize = 2 * cell::sched::MAX_COMPONENT_BYTES;

#[derive(Clone, Default)]
enum Scope {
    #[default]
    Disabled,
    Images(HashSet<Cid>),
    General,
}

/// Omitted registration fields grant no authority.
#[derive(Clone, Default)]
pub struct ExecutionCeiling {
    scope: Scope,
    limits: FuelLimits,
}

impl ExecutionCeiling {
    pub fn general(limits: FuelLimits) -> Self {
        Self {
            scope: Scope::General,
            limits,
        }
    }

    pub fn images(images: impl IntoIterator<Item = Cid>, limits: FuelLimits) -> Self {
        Self {
            scope: Scope::Images(images.into_iter().collect()),
            limits,
        }
    }

    pub fn decode(wire: execution_ceiling::Reader<'_>) -> capnp::Result<Self> {
        let limits = read_limits(wire.get_lifetime()?, wire.get_per_epoch()?)?;
        match wire.which()? {
            execution_ceiling::Disabled(()) => Ok(Self::default()),
            execution_ceiling::General(()) => Ok(Self::general(limits)),
            execution_ceiling::Images(images) => {
                let mut allowed = HashSet::new();
                for text in images? {
                    let text = text?.to_str()?;
                    let invalid = || capnp::Error::failed("invalid executable CID".into());
                    let cid = ipfs::cid_identity::parse_cid(text).map_err(|_| invalid())?;
                    // Canonical CIDv1/raw/BLAKE3-256 as emitted by routing_key::derive.
                    if cid.to_string() != text
                        || cid.codec() != 0x55
                        || cid.hash().code() != 0x1e
                        || cid.hash().size() != 32
                    {
                        return Err(invalid());
                    }
                    allowed.insert(cid);
                }
                Ok(Self::images(allowed, limits))
            }
        }
    }

    pub fn intersect(&self, requested: &Self) -> Self {
        let scope = match (&self.scope, &requested.scope) {
            (Scope::Disabled, _) | (_, Scope::Disabled) => Scope::Disabled,
            (Scope::General, other) | (other, Scope::General) => other.clone(),
            (Scope::Images(left), Scope::Images(right)) => {
                Scope::Images(left.intersection(right).copied().collect())
            }
        };
        Self {
            scope,
            limits: self.limits.intersect(requested.limits),
        }
    }

    pub fn is_disabled(&self) -> bool {
        matches!(self.scope, Scope::Disabled)
            || matches!(&self.scope, Scope::Images(images) if images.is_empty())
    }
}

/// Construct from the same generation resources as PID0, with the
/// intersection of Host restrictions and PID0's registration ceiling.
#[derive(Clone)]
pub struct ExecutionFactory(Rc<Resources>);

struct Resources {
    wasm_debug: bool,
    guard: EpochGuard,
    engine: cell::engine::RuntimeEngine,
    compile_tx: Option<mpsc::Sender<CompileRequest>>,
    cache_policy: CachePolicy,
    filesystem: Arc<cache::HostResources>,
    pinset: Option<Arc<cache::PinsetCache>>,
    registry: OutboundRegistry,
    ceiling: ExecutionCeiling,
}

impl ExecutionFactory {
    /// Native construction for a trusted caller with an established owner.
    /// Never convert an existing Runtime grant or expose this through the offer.
    pub fn runtime_v2(
        &self,
        owner: UserId,
        limits: FuelLimits,
        client: ipfs::HttpClient,
    ) -> capnp::Result<system_capnp::runtime_v2::Client> {
        self.0.guard.check()?;
        if !matches!(self.0.ceiling.scope, Scope::General) {
            return Err(capnp::Error::failed("general execution disabled".into()));
        }
        if self.0.compile_tx.is_none() {
            return Err(capnp::Error::failed(
                "RuntimeV2 requires compilation service".into(),
            ));
        }
        Ok(capnp_rpc::new_client(content::RuntimeV2 {
            runtime: self.0.runtime(owner, limits),
            client,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        wasm_debug: bool,
        guard: EpochGuard,
        engine: cell::engine::RuntimeEngine,
        compile_tx: Option<mpsc::Sender<CompileRequest>>,
        cache_policy: CachePolicy,
        filesystem: Arc<cache::HostResources>,
        pinset: Option<Arc<cache::PinsetCache>>,
        registry: OutboundRegistry,
        ceiling: ExecutionCeiling,
    ) -> Self {
        Self(Rc::new(Resources {
            wasm_debug,
            guard,
            engine,
            compile_tx,
            cache_policy,
            filesystem,
            pinset,
            registry,
            ceiling,
        }))
    }
}

impl Resources {
    fn runtime(&self, owner: UserId, limits: FuelLimits) -> RuntimeImpl {
        runtime_with_options(
            self.wasm_debug,
            self.guard.clone(),
            self.engine.clone(),
            self.compile_tx.clone(),
            self.cache_policy,
            self.filesystem.clone(),
            RuntimeClientOptions {
                grant: ExecutionGrant {
                    owner: Some(owner),
                    limits: self.ceiling.limits.intersect(limits),
                },
                pinset_cache: self.pinset.clone(),
                outbound_registry: self.registry.clone(),
                fuel_observer: None,
            },
        )
    }
}

impl ExecutionIssuer for ExecutionFactory {
    fn begin(&self) -> capnp::Result<ExecutionAttempt> {
        self.0.guard.check()?;
        if self.0.ceiling.is_disabled() {
            return Err(capnp::Error::failed("execution disabled".into()));
        }
        Ok(ExecutionAttempt::new(self.0.guard.clone(), |pending| {
            capnp_rpc::new_client(Offer {
                resources: self.0.clone(),
                pending,
                usage: Cell::default(),
            })
        }))
    }
}

struct Offer {
    resources: Rc<Resources>,
    pending: PendingExecution,
    usage: Cell<(usize, usize)>,
}

impl Offer {
    fn check_capacity(&self, bytes: usize) -> capnp::Result<()> {
        self.pending.check_open()?;
        let (count, used) = self.usage.get();
        if count >= MAX_PENDING_GRANTS || bytes > MAX_PENDING_BYTES - used {
            return Err(capnp::Error::overloaded("execution offer exhausted".into()));
        }
        Ok(())
    }

    // No yield between capacity check and staging on this LocalSet.
    fn stage<T: 'static>(
        &self,
        bytes: usize,
        build: impl FnOnce(UserId) -> T + 'static,
    ) -> capnp::Result<Deferred<T>> {
        let (count, used) = self.usage.get();
        let target = Rc::new(OnceCell::new());
        let weak = Rc::downgrade(&target);
        self.pending.stage(move |user| {
            if let Some(slot) = weak.upgrade() {
                slot.get_or_init(|| Rc::new(build(user)));
            }
        })?;
        self.usage.set((count + 1, used + bytes));
        Ok(Deferred(target))
    }
}

impl execution_offer::Server for Offer {
    async fn runtime(
        self: Rc<Self>,
        params: execution_offer::RuntimeParams,
        mut results: execution_offer::RuntimeResults,
    ) -> capnp::Result<()> {
        self.resources.guard.check()?;
        self.check_capacity(0)?;
        if !matches!(self.resources.ceiling.scope, Scope::General) {
            return Err(capnp::Error::failed("general execution withheld".into()));
        }
        let params = params.get()?;
        let limits = read_limits(params.get_lifetime()?, params.get_per_epoch()?)?;
        let resources = self.resources.clone();
        let _current = current_epoch(&self.resources.guard)?;
        let grant = self.stage(0, move |user| resources.runtime(user, limits))?;
        results.get().set_runtime(capnp_rpc::new_client(grant));
        Ok(())
    }

    async fn executor(
        self: Rc<Self>,
        params: execution_offer::ExecutorParams,
        mut results: execution_offer::ExecutorResults,
    ) -> capnp::Result<()> {
        self.resources.guard.check()?;
        let params = params.get()?;
        let limits = read_limits(params.get_lifetime()?, params.get_per_epoch()?)?;
        let wasm = params.get_wasm()?;
        if wasm.is_empty() || wasm.len() > cell::sched::MAX_COMPONENT_BYTES {
            return Err(capnp::Error::failed("invalid component size".into()));
        }
        self.check_capacity(wasm.len())?;
        if let Scope::Images(images) = &self.resources.ceiling.scope {
            if !images.contains(&cell::routing_key::derive(wasm)) {
                return Err(capnp::Error::failed("image withheld".into()));
            }
        }
        let resources = self.resources.clone();
        let bytecode = Arc::new(wasm.to_vec());
        let _current = current_epoch(&self.resources.guard)?;
        let grant = self.stage(wasm.len(), move |user| {
            resources.runtime(user, limits).executor(
                bytecode,
                tokio::sync::OnceCell::new(),
                resources.compile_tx.clone(),
            )
        })?;
        results.get().set_executor(capnp_rpc::new_client(grant));
        Ok(())
    }
}

// Forward the original Params directly at dispatch. A fresh client request
// would replace InvocationOrigin. A promise would queue pre-commit calls.
struct Deferred<T>(Rc<OnceCell<Rc<T>>>);

impl<T> Deferred<T> {
    fn active(&self) -> capnp::Result<Rc<T>> {
        self.0
            .get()
            .cloned()
            .ok_or_else(|| capnp::Error::failed("inactive execution grant".into()))
    }
}

#[allow(refining_impl_trait)]
impl runtime::Server for Deferred<RuntimeImpl> {
    fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        results: runtime::LoadResults,
    ) -> Promise<(), capnp::Error> {
        runtime::Server::load(pry!(self.active()), params, results)
    }
}

#[allow(refining_impl_trait)]
impl executor::Server for Deferred<ExecutorImpl> {
    fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        results: executor::SpawnResults,
    ) -> Promise<(), capnp::Error> {
        executor::Server::spawn(pry!(self.active()), params, results)
    }

    fn bytecode_cid(
        self: Rc<Self>,
        params: executor::BytecodeCidParams,
        results: executor::BytecodeCidResults,
    ) -> Promise<(), capnp::Error> {
        executor::Server::bytecode_cid(pry!(self.active()), params, results)
    }

    fn with_limits(
        self: Rc<Self>,
        params: executor::WithLimitsParams,
        results: executor::WithLimitsResults,
    ) -> Promise<(), capnp::Error> {
        executor::Server::with_limits(pry!(self.active()), params, results)
    }
}

#[cfg(test)]
#[path = "launcher_issuance_tests.rs"]
mod tests;
