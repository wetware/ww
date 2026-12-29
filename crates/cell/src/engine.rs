//! Canonical Wasmtime engine construction and persistent cache policy.
//!
//! Wasmtime owns compiled-code serialization, compatibility keys, and cache
//! cleanup. Wetware supplies a local directory and always falls back to an
//! uncached engine when that optimization cannot be initialized.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::lifecycle::{LifecycleMetrics, Outcome, WasmtimeLifecycleSnapshot};

use tokio::sync::watch;
use wasmtime::component::Component;
use wasmtime::{Cache, CacheConfig, Config, Engine, ModuleVersionStrategy};

/// Maximum flat fuel charge between sparse compiler checkpoints.
pub(crate) const FUEL_CHECKPOINT_INTERVAL: u32 = 1_024;

// Wasmtime's default serialized version records only the major release. Update
// this identifier with the fork pin so old machine code cannot cross the upgrade.
const WASMTIME_ARTIFACT_VERSION: &str = "ww-48.0.11-07f22883c4acbdbbb406f720a0b7f479fbfb25fd";

/// Directory for Wasmtime's persistent compilation cache.
pub const CWASM_DIR_ENV: &str = "WW_CWASM_DIR";
/// Set to 1 to disable both explicit and automatic persistent caching.
pub const CWASM_DISABLE_ENV: &str = "WW_CWASM_DISABLE";
/// Wasmtime cache cleanup threshold, in bytes.
pub const CWASM_CACHE_MAX_BYTES_ENV: &str = "WW_CWASM_CACHE_MAX_BYTES";
/// Conservative default below the production PVC capacity.
pub const DEFAULT_CWASM_CACHE_MAX_BYTES: u64 = 320 * 1024 * 1024;

/// Operational state of the optional persistent compilation cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WasmtimeCacheState {
    Disabled,
    Enabled,
    Fallback,
}

impl WasmtimeCacheState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
            Self::Fallback => "fallback",
        }
    }
}

/// Point-in-time data used by the local Prometheus endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WasmtimeCacheSnapshot {
    pub state: WasmtimeCacheState,
    pub hits: u64,
    /// Successful cache writes after compilation, not lookup misses.
    pub stores: u64,
    /// Calls to the canonical `Component::from_binary` path. Cache hits are
    /// included because Wasmtime resolves them inside that API.
    pub component_compilations: u64,
}

/// Read-only handle for Wasmtime cache state and counters.
#[derive(Clone)]
pub struct WasmtimeCacheMetrics {
    factory: Arc<EngineFactory>,
}

/// A Wasmtime engine paired with its host-published epoch clock.
#[derive(Clone)]
pub struct RuntimeEngine {
    engine: Arc<Engine>,
    epoch_rx: watch::Receiver<u64>,
    epoch_sequence: Arc<Mutex<u64>>,
    fuel_metrics: crate::metrics::FuelMetrics,
}

/// The sole publisher for one [`RuntimeEngine`]'s epoch clock.
pub struct EpochPublisher {
    engine: Arc<Engine>,
    epoch_tx: watch::Sender<u64>,
    epoch_sequence: Arc<Mutex<u64>>,
}

/// One Cell's independently observed view of the runtime epoch clock.
pub struct EpochSubscription {
    epoch_rx: watch::Receiver<u64>,
    epoch_sequence: Arc<Mutex<u64>>,
}

impl RuntimeEngine {
    /// Return the Host collector shared by every Cell using this runtime.
    pub fn fuel_metrics(&self) -> crate::metrics::FuelMetrics {
        self.fuel_metrics.clone()
    }

    /// Return the raw Wasmtime engine used for compilation and Store creation.
    pub fn engine(&self) -> Arc<Engine> {
        Arc::clone(&self.engine)
    }

    /// Return the latest epoch sequence published after its engine increment.
    pub fn current_epoch(&self) -> u64 {
        *self.epoch_rx.borrow()
    }

    /// Subscribe to future epochs, treating the current publication as seen.
    pub fn subscribe(&self) -> EpochSubscription {
        let mut epoch_rx = self.epoch_rx.clone();
        epoch_rx.borrow_and_update();
        EpochSubscription {
            epoch_rx,
            epoch_sequence: Arc::clone(&self.epoch_sequence),
        }
    }
}

impl EpochPublisher {
    /// Advance Wasmtime's epoch and then publish the paired epoch sequence.
    pub fn tick(&mut self) -> u64 {
        let mut sequence = self
            .epoch_sequence
            .lock()
            .expect("runtime epoch sequence lock poisoned");
        let next = sequence
            .checked_add(1)
            .expect("runtime epoch sequence overflow");
        self.engine.increment_epoch();
        *sequence = next;
        self.epoch_tx.send_replace(next);
        next
    }
}

impl EpochSubscription {
    /// Return the latest epoch sequence published after its engine increment.
    pub fn current_epoch(&self) -> u64 {
        *self.epoch_rx.borrow()
    }

    /// Return the sequence paired with the latest Wasmtime epoch increment.
    pub(crate) fn engine_epoch(&self) -> u64 {
        *self
            .epoch_sequence
            .lock()
            .expect("runtime epoch sequence lock poisoned")
    }

    /// Wait for the next published epoch and return its sequence.
    pub async fn changed(&mut self) -> Result<u64, watch::error::RecvError> {
        self.epoch_rx.changed().await?;
        Ok(*self.epoch_rx.borrow_and_update())
    }
}

impl WasmtimeCacheMetrics {
    pub fn snapshot(&self) -> WasmtimeCacheSnapshot {
        self.factory.snapshot()
    }

    /// Return the snapshot and the number of successful canonical calls
    /// unaccounted for by a cache hit or store. Only meaningful with a cache.
    /// Wasmtime records hits and stores before returning. Sample successes
    /// first to reduce skew. The counters have no joint ordering across
    /// threads, so concurrent observations can overstate or mask a gap.
    pub fn snapshot_with_persistence_gap(&self) -> (WasmtimeCacheSnapshot, Option<u64>) {
        let successes = self.factory.compilation.snapshot().success;
        let cache = self.snapshot();
        let gap = (cache.state == WasmtimeCacheState::Enabled).then(|| {
            successes
                .saturating_sub(cache.hits)
                .saturating_sub(cache.stores)
        });
        (cache, gap)
    }

    /// Completed operations across the same process-wide factory lifetime.
    pub fn lifecycle_snapshot(&self) -> WasmtimeLifecycleSnapshot {
        WasmtimeLifecycleSnapshot {
            compilation: self.factory.compilation.snapshot(),
            instantiation: self.factory.instantiation.snapshot(),
        }
    }
}

#[derive(Clone, Debug)]
struct CacheSettings {
    directory: PathBuf,
    max_bytes: u64,
}

impl CacheSettings {
    fn directory(
        disable: Option<&std::ffi::OsStr>,
        explicit: Option<PathBuf>,
        default: fn() -> Result<Option<PathBuf>, String>,
    ) -> Result<Option<PathBuf>, String> {
        match disable {
            Some(value) if value == "1" => return Ok(None),
            Some(value) if value != "0" => {
                return Err(format!("{CWASM_DISABLE_ENV} must be 0 or 1"))
            }
            _ => {}
        }
        match explicit {
            Some(directory) => Ok(Some(directory)),
            None => default(),
        }
    }

    fn from_env(default: fn() -> Result<Option<PathBuf>, String>) -> Result<Option<Self>, String> {
        let Some(directory) = Self::directory(
            std::env::var_os(CWASM_DISABLE_ENV).as_deref(),
            std::env::var_os(CWASM_DIR_ENV).map(PathBuf::from),
            default,
        )?
        else {
            return Ok(None);
        };

        let max_bytes = match std::env::var(CWASM_CACHE_MAX_BYTES_ENV) {
            Ok(value) => value.parse::<u64>().map_err(|_| {
                format!(
                    "{CWASM_CACHE_MAX_BYTES_ENV} must be a positive integer byte count, got {value:?}"
                )
            })?,
            Err(std::env::VarError::NotPresent) => DEFAULT_CWASM_CACHE_MAX_BYTES,
            Err(error) => return Err(format!("failed to read {CWASM_CACHE_MAX_BYTES_ENV}: {error}")),
        };

        if max_bytes == 0 {
            return Err(format!(
                "{CWASM_CACHE_MAX_BYTES_ENV} must be greater than zero"
            ));
        }

        Ok(Some(Self {
            directory,
            max_bytes,
        }))
    }
}

/// The single process-wide owner of Wasmtime cache policy and counters.
struct EngineFactory {
    cache: Option<Cache>,
    state: WasmtimeCacheState,
    component_compilations: AtomicU64,
    compilation: LifecycleMetrics,
    instantiation: LifecycleMetrics,
}

impl EngineFactory {
    fn from_settings(settings: Result<Option<CacheSettings>, String>) -> Self {
        match settings {
            Ok(None) => {
                tracing::info!(state = "disabled", "Wasmtime persistent cache disabled");
                Self::without_cache(WasmtimeCacheState::Disabled)
            }
            Ok(Some(settings)) => {
                let mut config = CacheConfig::new();
                config.with_directory(&settings.directory);
                config.with_files_total_size_soft_limit(settings.max_bytes);

                match Cache::new(config) {
                    Ok(cache) => {
                        tracing::info!(
                            state = "enabled",
                            directory = %settings.directory.display(),
                            max_bytes = settings.max_bytes,
                            "Wasmtime persistent cache enabled"
                        );
                        Self {
                            cache: Some(cache),
                            state: WasmtimeCacheState::Enabled,
                            component_compilations: AtomicU64::new(0),
                            compilation: LifecycleMetrics::default(),
                            instantiation: LifecycleMetrics::default(),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            event_code = 301u16,
                            state = "fallback",
                            directory = %settings.directory.display(),
                            error = error.as_ref() as &dyn std::error::Error,
                            "Wasmtime persistent cache unavailable; compiling without it"
                        );
                        Self::without_cache(WasmtimeCacheState::Fallback)
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    event_code = 302u16,
                    state = "fallback",
                    error = %error,
                    "Wasmtime persistent cache configuration invalid; compiling without it"
                );
                Self::without_cache(WasmtimeCacheState::Fallback)
            }
        }
    }

    fn without_cache(state: WasmtimeCacheState) -> Self {
        Self {
            cache: None,
            state,
            component_compilations: AtomicU64::new(0),
            compilation: LifecycleMetrics::default(),
            instantiation: LifecycleMetrics::default(),
        }
    }

    fn config(&self) -> Config {
        let mut config = Config::new();
        config
            .module_version(ModuleVersionStrategy::Custom(
                WASMTIME_ARTIFACT_VERSION.into(),
            ))
            .expect("static module version fits in 255 bytes");
        config.consume_fuel(true);
        // The sparse compiler profile includes flat operator costs and zero variable costs.
        config.fuel_checkpoint_interval(Some(FUEL_CHECKPOINT_INTERVAL));
        // Epoch: the ExecutorPool's tick task calls Engine::increment_epoch()
        // to reach every Store's epoch_deadline_callback.
        config.epoch_interruption(true);
        // Native WASI P3 components use the Component Model async ABI and
        // concurrent task support. Every Cell still owns exactly one Store.
        config.wasm_component_model_async(true);
        config.wasm_component_model_async_stackful(true);
        config.wasm_component_model_threading(true);
        if let Some(cache) = &self.cache {
            config.cache(Some(cache.clone()));
        }
        config
    }

    fn engine(&self) -> wasmtime::Result<Engine> {
        Engine::new(&self.config())
    }

    fn compile_component(&self, engine: &Engine, wasm: &[u8]) -> wasmtime::Result<Component> {
        self.component_compilations.fetch_add(1, Ordering::Relaxed);
        let start = Instant::now();
        let result = Component::from_binary(engine, wasm);
        self.compilation.record(
            if result.is_ok() {
                Outcome::Success
            } else {
                Outcome::Error
            },
            start.elapsed(),
        );
        result
    }

    fn snapshot(&self) -> WasmtimeCacheSnapshot {
        let (hits, stores) = self
            .cache
            .as_ref()
            .map(|cache| (cache.cache_hits() as u64, cache.cache_misses() as u64))
            .unwrap_or((0, 0));

        WasmtimeCacheSnapshot {
            state: self.state,
            hits,
            stores,
            component_compilations: self.component_compilations.load(Ordering::Relaxed),
        }
    }
}

static FACTORY: OnceLock<Arc<EngineFactory>> = OnceLock::new();

/// Select the installed CLI's storage policy before the first engine.
/// Library, bootstrap and release callers retain the explicit-only default.
pub fn init_installed_cache(default: fn() -> Result<Option<PathBuf>, String>) {
    FACTORY.get_or_init(|| {
        Arc::new(EngineFactory::from_settings(CacheSettings::from_env(
            default,
        )))
    });
}

fn engine_factory() -> &'static Arc<EngineFactory> {
    FACTORY.get_or_init(|| {
        Arc::new(EngineFactory::from_settings(CacheSettings::from_env(
            || Ok(None),
        )))
    })
}

/// Build the canonical Wasmtime `Config` for wetware cells.
pub fn wasm_engine_config() -> Config {
    engine_factory().config()
}

/// Build an engine from the process-shared canonical factory.
pub fn wasm_engine() -> wasmtime::Result<Engine> {
    engine_factory().engine()
}

/// Build a canonical Wasmtime engine together with its epoch publisher.
pub fn runtime_engine() -> wasmtime::Result<(RuntimeEngine, EpochPublisher)> {
    runtime_engine_with_fuel_metrics(crate::metrics::FuelMetrics::default())
}

/// Build a runtime connected to an existing Host-lifetime fuel collector.
pub fn runtime_engine_with_fuel_metrics(
    fuel_metrics: crate::metrics::FuelMetrics,
) -> wasmtime::Result<(RuntimeEngine, EpochPublisher)> {
    let engine = Arc::new(wasm_engine()?);
    let (epoch_tx, epoch_rx) = watch::channel(0);
    let epoch_sequence = Arc::new(Mutex::new(0));
    Ok((
        RuntimeEngine {
            engine: Arc::clone(&engine),
            epoch_rx,
            epoch_sequence: Arc::clone(&epoch_sequence),
            fuel_metrics,
        },
        EpochPublisher {
            engine,
            epoch_tx,
            epoch_sequence,
        },
    ))
}

/// Return the live Wasmtime cache state and counters.
pub fn wasmtime_cache_metrics() -> WasmtimeCacheMetrics {
    WasmtimeCacheMetrics {
        factory: Arc::clone(engine_factory()),
    }
}

/// Compile a component through the canonical accounting boundary.
pub fn compile_component(engine: &Engine, wasm: &[u8]) -> wasmtime::Result<Component> {
    engine_factory().compile_component(engine, wasm)
}

pub(crate) fn record_instantiation(outcome: Outcome, elapsed: Duration) {
    engine_factory().instantiation.record(outcome, elapsed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component_bytes() -> Vec<u8> {
        wat::parse_str("(component)").expect("minimal component")
    }

    fn memory_fill_fuel(factory: &EngineFactory, length: i32) -> u64 {
        let engine = factory.engine().expect("engine");
        let module = wasmtime::Module::new(
            &engine,
            r#"
                (module
                    (memory 1)
                    (func (export "fill") (param i32)
                        i32.const 0
                        i32.const 0
                        local.get 0
                        memory.fill))
            "#,
        )
        .expect("memory.fill module");
        let mut store = wasmtime::Store::new(&engine, ());
        store.set_epoch_deadline(u64::MAX);
        let initial_fuel = 10_000;
        store.set_fuel(initial_fuel).expect("initial fuel");
        let instance = wasmtime::Instance::new(&mut store, &module, &[]).expect("instance");
        instance
            .get_typed_func::<i32, ()>(&mut store, "fill")
            .expect("fill export")
            .call(&mut store, length)
            .expect("memory.fill call");
        initial_fuel - store.get_fuel().expect("remaining fuel")
    }

    #[test]
    fn bulk_operation_fuel_matches_wasmtime_45_flat_accounting() {
        let factory = EngineFactory::from_settings(Ok(None));
        assert_eq!(
            memory_fill_fuel(&factory, 0),
            memory_fill_fuel(&factory, 4096)
        );
    }

    #[test]
    fn size_dependent_segment_can_exceed_the_runtime_yield_reserve() {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config).expect("default-cost engine");
        let fill_length = crate::sched::YIELD_RESERVE + 1;
        let memory_pages = fill_length.div_ceil(65_536);
        let module = wasmtime::Module::new(
            &engine,
            format!(
                r#"
                (module
                    (memory {memory_pages})
                    (func (export "fill")
                        i32.const 0
                        i32.const 0
                        i32.const {fill_length}
                        memory.fill))
            "#
            ),
        )
        .expect("memory.fill module");
        let mut store = wasmtime::Store::new(&engine, ());
        store
            .set_fuel(crate::sched::YIELD_RESERVE)
            .expect("runtime reserve fuel");
        let instance = wasmtime::Instance::new(&mut store, &module, &[]).expect("instance");
        let error = instance
            .get_typed_func::<(), ()>(&mut store, "fill")
            .expect("fill export")
            .call(&mut store, ())
            .expect_err("size-dependent segment must exceed the runtime reserve");
        assert!(
            format!("{error:#}").contains("all fuel consumed by WebAssembly"),
            "unexpected segment failure: {error:#}"
        );
    }

    #[test]
    fn production_engine_accepts_component_model_async() {
        let factory = EngineFactory::from_settings(Ok(None));
        let engine = factory.engine().expect("engine");
        Component::new(&engine, "(component (type (func async)))")
            .expect("production engine must accept component-model async");
    }

    #[test]
    fn cache_selection_is_lazy_and_disable_takes_precedence() {
        let unused = || panic!("must not create a default cache");
        let explicit = Some(PathBuf::from("operator"));
        assert_eq!(
            CacheSettings::directory(None, explicit.clone(), unused).unwrap(),
            explicit
        );
        assert!(
            CacheSettings::directory(Some("1".as_ref()), explicit, unused)
                .unwrap()
                .is_none()
        );
        assert!(CacheSettings::directory(Some("1".as_ref()), None, unused)
            .unwrap()
            .is_none());
        assert!(CacheSettings::directory(Some("bad".as_ref()), None, unused).is_err());
        assert_eq!(
            CacheSettings::directory(None, None, || Ok(Some("auto".into()))).unwrap(),
            Some("auto".into())
        );
        assert!(CacheSettings::directory(None, None, || Err("unsafe".into())).is_err());
    }

    #[test]
    fn disabled_cache_still_compiles_components() {
        let factory = EngineFactory::from_settings(Ok(None));
        let engine = factory.engine().expect("engine");
        factory
            .compile_component(&engine, &component_bytes())
            .expect("component compiles without cache");

        assert_eq!(factory.snapshot().state, WasmtimeCacheState::Disabled);
        assert_eq!(factory.snapshot().component_compilations, 1);
        assert_eq!(factory.compilation.snapshot().success, 1);
        assert_eq!(factory.compilation.snapshot().duration.count, 1);
    }

    #[test]
    fn configured_cache_hits_across_fresh_engines() {
        let dir = tempfile::tempdir().expect("cache directory");
        let factory = EngineFactory::from_settings(Ok(Some(CacheSettings {
            directory: dir.path().to_path_buf(),
            max_bytes: DEFAULT_CWASM_CACHE_MAX_BYTES,
        })));
        let wasm = component_bytes();

        let first = factory.engine().expect("first engine");
        factory
            .compile_component(&first, &wasm)
            .expect("first component compile");
        assert_eq!(factory.snapshot().stores, 1);

        let second = factory.engine().expect("second engine");
        factory
            .compile_component(&second, &wasm)
            .expect("second component compile");
        let snapshot = factory.snapshot();
        assert_eq!(snapshot.state, WasmtimeCacheState::Enabled);
        assert_eq!(snapshot.hits, 1);
        assert_eq!(snapshot.stores, 1);
        assert_eq!(snapshot.component_compilations, 2);
        assert_eq!(factory.compilation.snapshot().success, 2);
        assert_eq!(factory.compilation.snapshot().duration.count, 2);
    }

    #[test]
    fn cache_write_failure_after_initialization_leaves_a_persistence_gap() {
        let dir = tempfile::tempdir().unwrap();
        let factory = Arc::new(EngineFactory::from_settings(Ok(Some(CacheSettings {
            directory: dir.path().to_path_buf(),
            max_bytes: DEFAULT_CWASM_CACHE_MAX_BYTES,
        }))));
        let metrics = WasmtimeCacheMetrics {
            factory: factory.clone(),
        };
        let engine = factory.engine().unwrap();
        let wasm = component_bytes();
        // Obstruct the first write after startup, even when testing as root.
        let modules = dir.path().join("modules");
        std::fs::write(&modules, b"blocked").unwrap();
        assert!(factory.compile_component(&engine, b"invalid").is_err());
        assert_eq!(metrics.snapshot_with_persistence_gap().1, Some(0));
        factory.compile_component(&engine, &wasm).unwrap();
        let (snapshot, gap) = metrics.snapshot_with_persistence_gap();
        assert_eq!(snapshot.state, WasmtimeCacheState::Enabled);
        assert_eq!((snapshot.hits, snapshot.stores, gap), (0, 0, Some(1)));

        std::fs::remove_file(modules).unwrap();
        factory.compile_component(&engine, &wasm).unwrap();
        factory.compile_component(&engine, &wasm).unwrap();
        let (snapshot, gap) = metrics.snapshot_with_persistence_gap();
        assert_eq!((snapshot.hits, snapshot.stores, gap), (1, 1, Some(1)));
    }

    #[test]
    fn canonical_engine_rejects_artifacts_with_the_previous_version() {
        let factory = EngineFactory::from_settings(Ok(None));
        let current = factory.engine().unwrap();
        let mut previous_config = factory.config();
        previous_config
            .module_version(ModuleVersionStrategy::Custom("48".into()))
            .unwrap();
        let previous = Engine::new(&previous_config).unwrap();

        let module = previous
            .precompile_module(&wat::parse_str("(module (func))").unwrap())
            .unwrap();
        let component = previous.precompile_component(&component_bytes()).unwrap();
        // SAFETY: both artifacts came from this test's compiler.
        unsafe {
            let module_error = wasmtime::Module::deserialize(&current, &module).unwrap_err();
            let component_error = Component::deserialize(&current, &component)
                .expect_err("old component version accepted");
            for error in [module_error, component_error] {
                assert!(format!("{error:#}").contains("incompatible version"));
            }
        }
    }

    #[test]
    fn invalid_cache_directory_falls_back_without_blocking_compile() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, "cache cannot be created here").expect("fixture file");
        let factory = EngineFactory::from_settings(Ok(Some(CacheSettings {
            directory: file,
            max_bytes: DEFAULT_CWASM_CACHE_MAX_BYTES,
        })));

        let engine = factory.engine().expect("fallback engine");
        factory
            .compile_component(&engine, &component_bytes())
            .expect("fallback still compiles");
        assert_eq!(factory.snapshot().state, WasmtimeCacheState::Fallback);
        assert_eq!(factory.compilation.snapshot().success, 1);
    }

    #[test]
    fn invalid_cache_budget_falls_back_without_blocking_compile() {
        let factory = EngineFactory::from_settings(Err("zero cache budget".to_string()));
        let engine = factory.engine().expect("fallback engine");
        factory
            .compile_component(&engine, &component_bytes())
            .expect("fallback still compiles");
        assert_eq!(factory.snapshot().state, WasmtimeCacheState::Fallback);
    }

    #[test]
    fn configured_cache_uses_requested_soft_limit() {
        let dir = tempfile::tempdir().expect("cache directory");
        let max_bytes = 123_456;
        let factory = EngineFactory::from_settings(Ok(Some(CacheSettings {
            directory: dir.path().to_path_buf(),
            max_bytes,
        })));
        assert_eq!(
            factory
                .cache
                .as_ref()
                .expect("enabled cache")
                .files_total_size_soft_limit(),
            max_bytes
        );
    }

    #[test]
    fn compilation_errors_and_concurrent_engines_share_retained_history() {
        let factory = Arc::new(EngineFactory::from_settings(Ok(None)));
        let metrics = WasmtimeCacheMetrics {
            factory: factory.clone(),
        };
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let factory = factory.clone();
                scope.spawn(move || {
                    let engine = factory.engine().unwrap();
                    factory
                        .compile_component(&engine, &component_bytes())
                        .unwrap();
                    assert!(factory
                        .compile_component(&engine, b"invalid component")
                        .is_err());
                });
            }
        });
        drop(factory);
        assert_eq!(metrics.snapshot_with_persistence_gap().1, None);
        let snapshot = metrics.lifecycle_snapshot();
        assert_eq!(metrics.snapshot().component_compilations, 8);
        assert_eq!(snapshot.compilation.success, 4);
        assert_eq!(snapshot.compilation.error, 4);
        assert_eq!(snapshot.compilation.timeout, 0);
        assert_eq!(snapshot.compilation.duration.count, 8);
        assert!(snapshot.compilation.duration.sum_nanos > 0);
        assert_eq!(snapshot.instantiation, Default::default());
    }

    #[test]
    fn runtime_engine_clones_share_the_same_wasmtime_engine() {
        let (runtime_engine, _publisher) = runtime_engine().expect("runtime engine");
        let cloned = runtime_engine.clone();

        assert!(Arc::ptr_eq(&runtime_engine.engine(), &cloned.engine()));
    }

    #[test]
    fn publisher_tick_advances_the_shared_epoch_sequence() {
        let (runtime_engine, mut publisher) = runtime_engine().expect("runtime engine");

        assert_eq!(runtime_engine.current_epoch(), 0);
        assert_eq!(publisher.tick(), 1);
        assert_eq!(runtime_engine.current_epoch(), 1);
        assert_eq!(publisher.tick(), 2);
        assert_eq!(runtime_engine.current_epoch(), 2);
    }

    #[test]
    fn callback_epoch_observation_is_serialized_with_tick() {
        let (runtime_engine, publisher) = runtime_engine().expect("runtime engine");
        let subscription = runtime_engine.subscribe();
        let sequence = Arc::clone(&publisher.epoch_sequence);
        let sequence_guard = sequence.lock().expect("epoch sequence lock");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (observed_tx, observed_rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            started_tx.send(()).expect("announce epoch reader");
            observed_tx
                .send(subscription.engine_epoch())
                .expect("publish callback epoch");
        });

        started_rx.recv().expect("epoch reader started");
        assert!(
            observed_rx
                .recv_timeout(std::time::Duration::from_millis(20))
                .is_err(),
            "callback epoch observation escaped the tick critical section"
        );
        drop(sequence_guard);
        assert_eq!(observed_rx.recv().expect("callback epoch"), 0);
        reader.join().expect("epoch reader thread");
    }

    #[tokio::test]
    async fn new_subscription_marks_the_current_epoch_as_its_baseline() {
        let (runtime_engine, mut publisher) = runtime_engine().expect("runtime engine");
        assert_eq!(publisher.tick(), 1);

        let mut subscription = runtime_engine.subscribe();
        assert_eq!(subscription.current_epoch(), 1);
        assert!(
            futures::poll!(Box::pin(subscription.changed())).is_pending(),
            "a fresh subscription must not observe ticks from before subscription"
        );

        assert_eq!(publisher.tick(), 2);
        assert_eq!(subscription.changed().await.expect("second epoch"), 2);
    }

    #[tokio::test]
    async fn tick_before_changed_is_not_lost() {
        let (runtime_engine, mut publisher) = runtime_engine().expect("runtime engine");
        let mut subscription = runtime_engine.subscribe();

        assert_eq!(publisher.tick(), 1);
        assert_eq!(subscription.changed().await.expect("published epoch"), 1);
    }

    #[tokio::test]
    async fn dropping_the_publisher_closes_subscriptions() {
        let (runtime_engine, publisher) = runtime_engine().expect("runtime engine");
        let mut subscription = runtime_engine.subscribe();

        drop(publisher);

        assert!(subscription.changed().await.is_err());
    }

    #[test]
    fn published_tick_also_advances_the_paired_wasmtime_engine() {
        use std::sync::atomic::AtomicBool;

        let (runtime_engine, mut publisher) = runtime_engine().expect("runtime engine");
        let engine = runtime_engine.engine();
        let module = wasmtime::Module::new(&engine, "(module (func (export \"run\")))")
            .expect("epoch probe module");
        let mut store = wasmtime::Store::new(&engine, ());
        store.set_fuel(u64::MAX).expect("probe fuel");
        let epoch_observed = Arc::new(AtomicBool::new(false));
        let callback_observed = Arc::clone(&epoch_observed);
        store.epoch_deadline_callback(move |_context| {
            callback_observed.store(true, Ordering::SeqCst);
            Ok(wasmtime::UpdateDeadline::Continue(1))
        });
        store.set_epoch_deadline(1);
        let instance = wasmtime::Instance::new(&mut store, &module, &[]).expect("probe instance");
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .expect("probe export");

        assert_eq!(publisher.tick(), 1);
        run.call(&mut store, ()).expect("run epoch probe");

        assert!(epoch_observed.load(Ordering::SeqCst));
    }
}
