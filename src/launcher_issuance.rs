//! Host issuance for a single registered policy generation.
//! No launcher, policy or guest can activate a grant through RPC.
use super::*;
#[cfg(native_cells)]
use crate::native::Allocation;
use crate::registration_capnp::execution_ceiling;
use authority::{ExecutionAttempt, ExecutionIssuer, PendingExecution};
use cid::Cid;
use std::{
    cell::{Cell, OnceCell},
    collections::HashSet,
    rc::Rc,
};

#[cfg(native_pull)]
use system_capnp::container_store;
use system_capnp::{execution_issuer, executor, runtime};

// Provisional per-authorization retention bounds. Count successfully staged
// grants even when policy drops its RPC references before returning.
const MAX_PENDING_GRANTS: usize = 16;
const MAX_PENDING_BYTES: usize = 2 * cell::sched::MAX_COMPONENT_BYTES;

#[derive(Clone, Default)]
pub(super) enum Scope {
    #[default]
    Disabled,
    Images(HashSet<Cid>),
    General,
}

/// Omitted registration fields grant no authority.
#[derive(Clone, Default)]
pub struct ExecutionCeiling {
    runtime: Scope,
    direct: Scope,
    acquire_runtime: bool,
    acquire_direct: Scope,
    limits: FuelLimits,
}

impl Scope {
    fn intersect(&self, requested: &Self) -> Self {
        match (self, requested) {
            (Self::Disabled, _) | (_, Self::Disabled) => Self::Disabled,
            (Self::General, other) | (other, Self::General) => other.clone(),
            (Self::Images(left), Self::Images(right)) => {
                let ids: HashSet<_> = left.intersection(right).copied().collect();
                if ids.is_empty() {
                    Self::Disabled
                } else {
                    Self::Images(ids)
                }
            }
        }
    }
}

impl ExecutionCeiling {
    pub fn general(limits: FuelLimits) -> Self {
        Self {
            runtime: Scope::General,
            direct: Scope::General,
            acquire_runtime: true,
            acquire_direct: Scope::General,
            limits,
        }
    }

    pub fn images(images: impl IntoIterator<Item = Cid>, limits: FuelLimits) -> Self {
        let ids: HashSet<_> = images.into_iter().collect();
        Self {
            direct: if ids.is_empty() {
                Scope::Disabled
            } else {
                Scope::Images(ids)
            },
            limits,
            ..Default::default()
        }
    }

    /// Permit retrieval of this exact raw identity. It must also be in the
    /// direct selection and independently allowed by the other ceilings.
    pub fn with_direct_acquisition(mut self, cid: Cid) -> Self {
        self.acquire_direct = Scope::Images([cid].into());
        self
    }

    /// The generated-program policy holds this loader privately and supplies bytes.
    pub fn with_inline_runtime(mut self) -> Self {
        self.runtime = Scope::General;
        self.acquire_runtime = false;
        self
    }

    pub fn decode(wire: execution_ceiling::Reader<'_>) -> capnp::Result<Self> {
        let runtime = scope::read_scope(wire.get_runtime()?)?;
        let direct = scope::read_scope(wire.get_direct()?)?;
        #[cfg(native_cells)]
        if !matches!(runtime.request().native, scope::Selection::None)
            || !matches!(direct.request().native, scope::Selection::None)
        {
            return Err(capnp::Error::failed("container execution withheld".into()));
        }
        Self::wasm(
            &runtime,
            &direct,
            read_limits(wire.get_limits()?)?,
            wire.get_limits()?.has_wasm(),
        )
    }

    #[cfg(native_cells)]
    pub(crate) fn registration(
        wire: execution_ceiling::Reader<'_>,
        operator: Option<&Arc<crate::native::Operator>>,
    ) -> capnp::Result<(Self, Option<(bool, Allocation)>)> {
        let Some(operator) = operator else {
            return Ok((Self::decode(wire)?, None));
        };
        let runtime = scope::read_scope(wire.get_runtime()?)?;
        let direct = scope::read_scope(wire.get_direct()?)?;
        let limits = wire.get_limits()?;
        let wasm = Self::wasm(
            &runtime,
            &direct,
            read_wasm_limits(limits)?,
            limits.has_wasm(),
        )?;
        // Never translate a request on the other route into this profile.
        let route = operator.runtime();
        let selection = if route { &runtime } else { &direct };
        let prepared = match selection.request().native {
            scope::Selection::None => None,
            selection => {
                let ceiling = operator
                    .job
                    .limits
                    .restrict(crate::native::Restrictions::read(limits)?)?;
                let profile = Allocation::prepared(operator.clone(), ceiling);
                if let scope::Selection::Only([(cid, platform)]) = selection {
                    scope::check_profile(&profile, *cid, platform)?;
                }
                Some((route, profile))
            }
        };
        if limits.has_native() && prepared.is_none() {
            return Err(capnp::Error::failed(
                "native limits without execution".into(),
            ));
        }
        Ok((wasm, prepared))
    }

    fn wasm(
        runtime: &scope::WireScope,
        direct: &scope::WireScope,
        limits: FuelLimits,
        restricted: bool,
    ) -> capnp::Result<Self> {
        let ceiling = Self {
            runtime: runtime.images()?,
            direct: direct.images()?,
            acquire_runtime: runtime.acquire,
            acquire_direct: if direct.acquire {
                Scope::General
            } else {
                Scope::Disabled
            },
            limits,
        };
        if ceiling.is_disabled() && restricted {
            return Err(capnp::Error::failed("Wasm limits without execution".into()));
        }
        Ok(ceiling)
    }

    pub fn intersect(&self, requested: &Self) -> Self {
        Self {
            runtime: self.runtime.intersect(&requested.runtime),
            direct: self.direct.intersect(&requested.direct),
            acquire_runtime: self.acquire_runtime && requested.acquire_runtime,
            acquire_direct: self.acquire_direct.intersect(&requested.acquire_direct),
            limits: self.limits.intersect(requested.limits),
        }
    }

    pub fn is_disabled(&self) -> bool {
        matches!(self.runtime, Scope::Disabled) && matches!(self.direct, Scope::Disabled)
    }
}

/// Construct from the same generation resources as PID0, with the
/// intersection of Host restrictions and PID0's registration ceiling.
#[derive(Clone)]
pub struct ExecutionFactory(Rc<Resources>);

#[derive(Clone)]
struct Resources {
    #[cfg(native_cells)]
    native: Option<Allocation>,
    #[cfg(native_cells)]
    native_direct: Option<Allocation>,
    #[cfg(native_pull)]
    container_store: Option<crate::container_store::Settings>,
    applications: Option<Arc<Applications>>,
    content_client: Option<ipfs::HttpClient>,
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

pub type Applications = dyn Fn(&LoginIssuer, ed25519_dalek::VerifyingKey) -> Vec<(&'static str, capnp::capability::Client)>
    + Send
    + Sync;

impl ExecutionFactory {
    /// Explicit operator opt-in, independent of the Wasm ceiling.
    #[cfg(native_cells)]
    pub fn with_native_direct(mut self, allocation: Allocation) -> Self {
        Rc::make_mut(&mut self.0).native_direct = Some(allocation);
        self
    }

    /// Permit policy to issue a Runtime restricted to this prepared allocation.
    #[cfg(native_cells)]
    pub fn with_native_runtime(mut self, allocation: Allocation) -> Self {
        Rc::make_mut(&mut self.0).native = Some(allocation);
        self
    }

    pub fn with_applications(mut self, applications: Option<Arc<Applications>>) -> Self {
        Rc::make_mut(&mut self.0).applications = applications;
        self
    }

    /// Offer an independent ContainerStore acquisition capability. Possession
    /// still grants no preparation, execution or Runtime authority.
    #[cfg(native_pull)]
    pub fn with_container_store(mut self, settings: crate::container_store::Settings) -> Self {
        Rc::make_mut(&mut self.0).container_store = Some(settings);
        self
    }

    /// Supply the Host's immutable retrieval facility to general Runtime grants.
    pub fn with_content_client(mut self, client: ipfs::HttpClient) -> Self {
        Rc::make_mut(&mut self.0).content_client = Some(client);
        self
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
            #[cfg(native_cells)]
            native: None,
            #[cfg(native_cells)]
            native_direct: None,
            #[cfg(native_pull)]
            container_store: None,
            applications: None,
            content_client: None,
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
    // Existing images registrations authorize direct issuance only. An
    // allocation is a separate operator opt-in, never implied by General.
    fn rights(&self) -> scope::Rights {
        scope::Rights {
            wasm: scope::WasmAccess::new(
                self.ceiling.runtime.clone(),
                self.content_client.is_some() && self.ceiling.acquire_runtime,
            ),
            fuel: self.ceiling.limits,
            #[cfg(native_cells)]
            native: self.native.clone().map(|profile| {
                let limits = profile.limits();
                (profile, limits)
            }),
        }
    }

    fn scoped_runtime(&self, owner: UserId, rights: scope::Rights) -> RuntimeImpl {
        let mut runtime = self.runtime(owner, rights.fuel);
        runtime.rights = rights;
        runtime.rights.fuel = self.ceiling.limits.intersect(runtime.rights.fuel);
        runtime
    }

    fn runtime(&self, owner: UserId, limits: FuelLimits) -> RuntimeImpl {
        runtime_with_options(
            self.wasm_debug,
            self.guard.clone(),
            self.engine.clone(),
            self.compile_tx.clone(),
            self.cache_policy,
            self.filesystem.clone(),
            RuntimeClientOptions {
                content_client: self.content_client.clone(),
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
        self.attempt(None)
    }

    fn begin_for(&self, verified: ed25519_dalek::VerifyingKey) -> capnp::Result<ExecutionAttempt> {
        self.attempt(Some(verified))
    }
}

impl ExecutionFactory {
    fn attempt(
        &self,
        verified: Option<ed25519_dalek::VerifyingKey>,
    ) -> capnp::Result<ExecutionAttempt> {
        self.0.guard.check()?;
        let enabled = !self.0.ceiling.is_disabled();
        #[cfg(native_cells)]
        let enabled = enabled || self.0.native.is_some() || self.0.native_direct.is_some();
        #[cfg(native_pull)]
        let enabled = enabled || self.0.container_store.is_some();
        if !enabled {
            return Err(capnp::Error::failed("execution disabled".into()));
        }
        let mut applications = Vec::new();
        let mut attempt = ExecutionAttempt::new(self.0.guard.clone(), |pending| {
            let issuer = LoginIssuer {
                resources: self.0.clone(),
                pending,
                usage: Cell::default(),
            };
            if let (Some(bind), Some(key)) = (&self.0.applications, verified) {
                applications = bind(&issuer, key);
                // The application batch reserves metadata only. Bound it separately
                // so policies that ignore offers retain their full RPC budget.
                issuer.usage.set((0, 0));
            }
            capnp_rpc::new_client(issuer)
        });
        attempt.applications = applications;
        let rights = self.0.rights();
        attempt.wasm_runtime =
            (!matches!(rights.wasm.images, Scope::Disabled)).then_some(rights.wasm.acquire);
        #[cfg(native_cells)]
        {
            attempt.container_runtime = rights.native.is_some();
        }
        #[cfg(native_pull)]
        {
            attempt.container_store = self.0.container_store.is_some();
        }
        Ok(attempt)
    }
}

/// Borrowed by the Host during application staging for one verified login.
pub struct LoginIssuer {
    resources: Rc<Resources>,
    pending: PendingExecution,
    usage: Cell<(usize, usize)>,
}

/// Committed Wasm image slots for one constrained application. The wire
/// client only sees the application's executor, never this constructor.
pub struct ApplicationImages {
    resources: Rc<Resources>,
    user: UserId,
    pins: Vec<(Cid, usize)>,
}

impl ApplicationImages {
    pub fn executor(
        &self,
        index: usize,
        bytes: Vec<u8>,
        limits: FuelLimits,
    ) -> capnp::Result<executor::Client> {
        self.resources.guard.check()?;
        let Some(&(cid, size)) = self.pins.get(index) else {
            return Err(capnp::Error::failed("unknown application image".into()));
        };
        if bytes.len() != size || cell::routing_key::derive(&bytes) != cid {
            return Err(capnp::Error::failed("application image mismatch".into()));
        }
        Ok(rpc::wasm_executor(
            self.resources.runtime(self.user, limits).executor(
                content::Binding::supplied(cid, Arc::new(bytes)),
                tokio::sync::OnceCell::new(),
                self.resources.compile_tx.clone(),
            ),
        ))
    }
}

impl LoginIssuer {
    pub fn guard(&self) -> &EpochGuard {
        &self.resources.guard
    }

    /// Reserve each pinned component against this attempt before any I/O.
    /// The constructor runs synchronously only after session installation.
    pub fn application<T: executor::Server + 'static>(
        &self,
        pins: Vec<(Cid, usize)>,
        build: impl FnOnce(ApplicationImages) -> T + 'static,
    ) -> capnp::Result<executor::Client> {
        self.resources.guard.check()?;
        if pins.is_empty() || pins.len() > MAX_PENDING_GRANTS - self.usage.get().0 {
            return Err(capnp::Error::overloaded(
                "application capacity exhausted".into(),
            ));
        }
        for (cid, size) in &pins {
            if !(1..=cell::sched::MAX_COMPONENT_BYTES).contains(size)
                || !scope::canonical_wasm(cid)
                || !self.resources.ceiling.direct.contains(cid)
            {
                return Err(capnp::Error::failed("application image withheld".into()));
            }
        }
        let bytes = pins.iter().map(|(_, size)| *size).sum();
        self.check_capacity(bytes)?;
        let resources = self.resources.clone();
        let additional = pins.len() - 1;
        let grant = self.stage(bytes, move |user| {
            build(ApplicationImages {
                resources,
                user,
                pins,
            })
        })?;
        let (count, used) = self.usage.get();
        self.usage.set((count + additional, used));
        Ok(rpc::wasm_executor(grant))
    }

    /// The private generated-program loader may only load supplied Wasm.
    pub fn stage_inline_runtime(&self, limits: FuelLimits) -> capnp::Result<runtime::Client> {
        let request = scope::Request {
            wasm: scope::Selection::Any,
            ..Default::default()
        };
        let limits = scope::RestrictionsByBackend {
            wasm: Some(limits),
            #[cfg(native_cells)]
            native: None,
        };
        Ok(capnp_rpc::new_client(self.stage_runtime(&request, limits)?))
    }

    fn stage_runtime(
        &self,
        request: &scope::Request<'_>,
        limits: scope::RestrictionsByBackend,
    ) -> capnp::Result<Deferred<RuntimeImpl>> {
        self.resources.guard.check()?;
        self.check_capacity(0)?;
        let resources = self.resources.clone();
        let rights = resources.rights().restrict(Some(request), limits)?;
        let charge = match &rights.wasm.images {
            Scope::Images(ids) => ids.len() * std::mem::size_of::<Cid>(),
            _ => 0,
        };
        self.check_capacity(charge)?;
        let _current = current_epoch(&self.resources.guard)?;
        self.stage(charge, move |user| resources.scoped_runtime(user, rights))
    }

    // A raw binding requires both acquisition rights and a provisioned source.
    fn stage_wasm(
        &self,
        input: cell::executable::Executable<'_>,
        limits: FuelLimits,
        acquire: bool,
        single_use: bool,
    ) -> capnp::Result<Deferred<ExecutorImpl>> {
        use cell::executable::Executable;
        self.resources.guard.check()?;
        self.check_capacity(0)?;
        let resources = self.resources.clone();
        let ceiling = &resources.ceiling;
        if matches!(ceiling.direct, Scope::Disabled) {
            return Err(capnp::Error::failed("image withheld".into()));
        }
        let (binding, charge) = match input {
            Executable::Bytecode(bytes) if !acquire => {
                if bytes.is_empty() || bytes.len() > cell::sched::MAX_COMPONENT_BYTES {
                    return Err(capnp::Error::failed("invalid component size".into()));
                }
                self.check_capacity(bytes.len())?;
                let id = cell::routing_key::derive(bytes);
                if matches!(&ceiling.direct, Scope::Images(images) if !images.contains(&id)) {
                    return Err(capnp::Error::failed("image withheld".into()));
                }
                (
                    content::Binding::supplied(id, Arc::new(bytes.to_vec())),
                    bytes.len(),
                )
            }
            Executable::Cid(id) if acquire => {
                let client = resources
                    .content_client
                    .as_ref()
                    .ok_or_else(|| capnp::Error::failed("image acquisition unavailable".into()))?;
                let charge = id.to_bytes().len();
                self.check_capacity(charge)?;
                let access = scope::WasmAccess {
                    images: ceiling.direct.clone(),
                    acquire: ceiling.acquire_direct.contains(&id),
                    traversal: Scope::Disabled,
                };
                (content::Binding::raw(id, &access, client)?, charge)
            }
            _ => return Err(capnp::Error::failed("unbound direct image".into())),
        };
        let _current = current_epoch(&self.resources.guard)?;
        self.stage(charge, move |user| {
            resources
                .runtime(user, limits)
                .executor(
                    binding,
                    tokio::sync::OnceCell::new(),
                    resources.compile_tx.clone(),
                )
                .restrict(Default::default(), single_use)
        })
    }

    fn check_capacity(&self, bytes: usize) -> capnp::Result<()> {
        self.pending.check_open()?;
        let (count, used) = self.usage.get();
        if count >= MAX_PENDING_GRANTS || bytes > MAX_PENDING_BYTES - used {
            return Err(capnp::Error::overloaded(
                "execution issuer exhausted".into(),
            ));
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

impl execution_issuer::Server for LoginIssuer {
    async fn runtime(
        self: Rc<Self>,
        params: execution_issuer::RuntimeParams,
        mut results: execution_issuer::RuntimeResults,
    ) -> capnp::Result<()> {
        self.resources.guard.check()?;
        self.check_capacity(0)?;
        if self.resources.rights().template().is_none() {
            return Err(capnp::Error::failed("general execution withheld".into()));
        }
        let params = params.get()?;
        let scope = scope::read_scope(params.get_scope()?)?;
        let grant =
            self.stage_runtime(&scope.request(), scope::restrictions(params.get_limits()?)?)?;
        results.get().set_runtime(capnp_rpc::new_client(grant));
        Ok(())
    }

    async fn container_store(
        self: Rc<Self>,
        _: execution_issuer::ContainerStoreParams,
        results: execution_issuer::ContainerStoreResults,
    ) -> capnp::Result<()> {
        self.resources.guard.check()?;
        self.check_capacity(0)?;
        #[cfg(native_pull)]
        {
            let mut results = results;
            let settings = self
                .resources
                .container_store
                .clone()
                .ok_or_else(|| capnp::Error::failed("container store unavailable".into()))?;
            let resources = self.resources.clone();
            let guard = self.resources.guard.clone();
            {
                let _current = current_epoch(&guard)?;
            }
            let grant = self.stage(0, move |owner| {
                crate::container_store::Service::new(
                    guard,
                    owner,
                    settings,
                    resources.content_client.clone(),
                )
            })?;
            results.get().set_store(capnp_rpc::new_client(grant));
            Ok(())
        }
        #[cfg(not(native_pull))]
        {
            let _ = results;
            Err(capnp::Error::failed("container store unavailable".into()))
        }
    }

    async fn executor(
        self: Rc<Self>,
        params: execution_issuer::ExecutorParams,
        mut results: execution_issuer::ExecutorResults,
    ) -> capnp::Result<()> {
        self.resources.guard.check()?;
        let params = params.get()?;
        self.check_capacity(0)?;
        // Never translate a general Wasm grant into a container selection.
        #[cfg(native_cells)]
        if let Some(profile) = &self.resources.native_direct {
            if let system_capnp::executable::Container(image) = params.get_executable()?.which()? {
                if params.get_acquire() {
                    return Err(capnp::Error::failed(
                        "container acquisition withheld".into(),
                    ));
                }
                let (cid, platform) = scope::read_container(image?)?;
                let profile = profile.clone();
                let ceiling = profile.limits();
                scope::check_profile(&profile, cid, platform)?;
                let charge = cid.to_bytes().len();
                let limits = ceiling.intersect(params.get_limits()?)?;
                self.check_capacity(charge)?;
                let single_use = params.get_single_use() || profile.single_use();
                let guard = self.resources.guard.clone();
                let registry = self.resources.registry.clone();
                let _current = current_epoch(&self.resources.guard)?;
                let grant = self.stage(charge, move |owner| {
                    crate::native::Grant::new(profile, limits, guard, owner, registry)
                        .with_single_use(single_use)
                })?;
                results.get().set_executor(capnp_rpc::new_client(grant));
                return Ok(());
            }
        }
        let limits = read_limits(params.get_limits()?)?;
        let input = cell::executable::Executable::read(params.get_executable()?)
            .map_err(|error| capnp::Error::failed(error.to_string()))?;
        let grant =
            self.stage_wasm(input, limits, params.get_acquire(), params.get_single_use())?;
        results.get().set_executor(rpc::wasm_executor(grant));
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
    fn with_limits(
        self: Rc<Self>,
        params: runtime::WithLimitsParams,
        results: runtime::WithLimitsResults,
    ) -> Promise<(), capnp::Error> {
        Promise::from_future(runtime::Server::with_limits(
            pry!(self.active()),
            params,
            results,
        ))
    }

    fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        results: runtime::LoadResults,
    ) -> Promise<(), capnp::Error> {
        Promise::from_future(runtime::Server::load(pry!(self.active()), params, results))
    }
}

#[cfg(native_pull)]
#[allow(refining_impl_trait)]
impl container_store::Server for Deferred<crate::container_store::Service> {
    fn acquire(
        self: Rc<Self>,
        params: container_store::AcquireParams,
        results: container_store::AcquireResults,
    ) -> Promise<(), capnp::Error> {
        Promise::from_future(container_store::Server::acquire(
            pry!(self.active()),
            params,
            results,
        ))
    }
}

#[allow(refining_impl_trait)]
impl<T: executor::Server + 'static> executor::Server for Deferred<T> {
    fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        results: executor::SpawnResults,
    ) -> Promise<(), capnp::Error> {
        Promise::from_future(executor::Server::spawn(
            pry!(self.active()),
            params,
            results,
        ))
    }

    fn executable_cid(
        self: Rc<Self>,
        params: executor::ExecutableCidParams,
        results: executor::ExecutableCidResults,
    ) -> Promise<(), capnp::Error> {
        Promise::from_future(executor::Server::executable_cid(
            pry!(self.active()),
            params,
            results,
        ))
    }

    fn with_limits(
        self: Rc<Self>,
        params: executor::WithLimitsParams,
        results: executor::WithLimitsResults,
    ) -> Promise<(), capnp::Error> {
        Promise::from_future(executor::Server::with_limits(
            pry!(self.active()),
            params,
            results,
        ))
    }
}

#[cfg(test)]
#[path = "launcher_issuance_tests.rs"]
mod tests;
