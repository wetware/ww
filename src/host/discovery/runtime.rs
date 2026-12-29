//! Production Host composition for discovery interface and connectivity grants.
//!
//! One runtime is owned by each kernel generation. It observes IPv4 interface
//! changes, opens one multicast Datagram Topic per eligible generation, and
//! exports the two root Membrane extras consumed by PID0. Normal shutdown
//! cancels drivers, joins local tasks and releases the views; abrupt drop
//! cancels drivers, revokes published entries synchronously and lets tracked
//! task cleanup finish on the owner's LocalSet.

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    num::{NonZeroU16, NonZeroUsize},
    rc::Rc,
};

use anyhow::{bail, ensure, Context, Result};
use authority::discovery_types::{
    parse_discovery_endpoint as parse_shared_endpoint, DiscoveryEndpoint,
    DEFAULT_DISCOVERY_ENDPOINT as DEFAULT_DISCOVERY_ENDPOINT_TEXT,
};
use libp2p::PeerId;
use rpc::{
    discovery::ConnectivityView,
    topic::datagram::{DatagramLimits, InterfaceView},
    topic::TopicLimits,
    NamedCapabilities, NetworkState,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::host::{
    discovery::{DiscoveryDialer, DiscoverySink},
    interfaces::InterfaceManager,
};

/// Default reserved IPv4 multicast endpoint ratified for LAN discovery.
pub const DEFAULT_DISCOVERY_ENDPOINT: SocketAddrV4 =
    SocketAddrV4::new(Ipv4Addr::new(228, 8, 8, 8), 8822);

/// Provisional production bounds for one Host discovery view.
pub const MAX_INTERFACE_ASSIGNMENTS: usize = 64;
pub const MAX_INTERFACE_OWNERS: usize = 8;
pub const MAX_PUBLISHED_INTERFACES: u16 = 8;

/// Fixed provisional Datagram budgets for discovery multicast. The receive
/// queue matches the Survey Cell inbox so admitted traffic cannot outrun one
/// scheduling turn; all limits are enforced before accepting work.
pub const DISCOVERY_DATAGRAM_LIMITS: DatagramLimits = DatagramLimits {
    ingress: TopicLimits {
        payload_bytes: 512,
        publications_per_second: 64,
        registrations: 2,
        queue_messages: 32,
        queue_bytes: 32 * (6 + 512),
    },
    egress_per_second: 64,
    egress_messages: 16,
    egress_bytes: 16 * 512,
};

/// Runtime configuration for one Host discovery generation.
#[derive(Clone, Copy, Debug)]
pub struct HostDiscoveryConfig {
    pub endpoint: SocketAddrV4,
    pub limits: DatagramLimits,
    pub max_assignments: NonZeroUsize,
    pub max_owners: NonZeroUsize,
    pub view_limit: NonZeroU16,
}

impl Default for HostDiscoveryConfig {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_DISCOVERY_ENDPOINT,
            limits: DISCOVERY_DATAGRAM_LIMITS,
            max_assignments: NonZeroUsize::new(MAX_INTERFACE_ASSIGNMENTS)
                .expect("assignment limit is nonzero"),
            max_owners: NonZeroUsize::new(MAX_INTERFACE_OWNERS).expect("owner limit is nonzero"),
            view_limit: NonZeroU16::new(MAX_PUBLISHED_INTERFACES)
                .expect("published interface limit is nonzero"),
        }
    }
}

impl HostDiscoveryConfig {
    /// Resolve the operator-selected endpoint from `WW_DISCOVER`, falling back
    /// to the ratified default. Explicit CLI precedence belongs to activation.
    pub fn for_value(value: Option<&str>) -> Result<Self> {
        let value = value.unwrap_or(DEFAULT_DISCOVERY_ENDPOINT_TEXT);
        parse_endpoint(value).map(|endpoint| Self {
            endpoint,
            ..Self::default()
        })
    }
}

/// Resolved production Host discovery state for one effective kernel root.
#[derive(Clone, Copy, Debug)]
pub enum HostDiscoveryActivation {
    /// No component exists at `/boot/discovery.wasm`; discovery is inactive
    /// and endpoint configuration is intentionally ignored.
    Absent,
    /// The component exists, but `WW_DISCOVER=off` opted out. Export no
    /// discovery extras and start no observer or multicast membership.
    Disabled,
    /// The component exists and selects this multicast endpoint.
    Multicast(HostDiscoveryConfig),
}

impl HostDiscoveryActivation {
    /// Pure resolution rule shared with PID0 semantics: absence wins before
    /// endpoint parsing, `off` disables an existing component, and multicast
    /// values are canonicalized through the shared parser.
    pub fn for_value(component_present: bool, value: Option<&str>) -> Result<Self> {
        if !component_present {
            return Ok(Self::Absent);
        }
        let value = value.unwrap_or(DEFAULT_DISCOVERY_ENDPOINT_TEXT);
        match parse_shared_endpoint(value) {
            Some(DiscoveryEndpoint::Disabled) => Ok(Self::Disabled),
            Some(DiscoveryEndpoint::Multicast(endpoint)) => {
                Ok(Self::Multicast(HostDiscoveryConfig {
                    endpoint,
                    ..HostDiscoveryConfig::default()
                }))
            }
            None => bail!("invalid WW_DISCOVER endpoint '{value}'"),
        }
    }

    /// Resolve the effective production activation for one kernel root. Only
    /// an existing component consults the explicit CLI override or
    /// `WW_DISCOVER`, matching PID0's absence-first ordering.
    pub async fn resolve(root: &cell::vfs::CidTree, selected: Option<&str>) -> Result<Self> {
        if !discovery_component_present(root).await? {
            return Ok(Self::Absent);
        }
        if let Some(value) = selected {
            return Self::for_value(true, Some(value));
        }
        let value = match std::env::var("WW_DISCOVER") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error).context("read WW_DISCOVER"),
        };
        Self::for_value(true, value.as_deref())
    }

    /// Effective environment value forwarded to PID0. Absent keeps the stock
    /// kernel environment unchanged; existing components receive canonical
    /// multicast text or the explicit opt-out sentinel.
    pub fn discovery_env(&self) -> Option<String> {
        match self {
            Self::Absent => None,
            Self::Disabled => Some("off".to_owned()),
            Self::Multicast(config) => Some(config.endpoint.to_string()),
        }
    }

    pub fn config(&self) -> Option<HostDiscoveryConfig> {
        match self {
            Self::Multicast(config) => Some(*config),
            Self::Absent | Self::Disabled => None,
        }
    }
}

/// Parse and validate a multicast endpoint (rejecting the opt-out sentinel).
pub fn parse_endpoint(value: &str) -> Result<SocketAddrV4> {
    match parse_shared_endpoint(value) {
        Some(DiscoveryEndpoint::Multicast(endpoint)) => Ok(endpoint),
        Some(DiscoveryEndpoint::Disabled) => {
            bail!("WW_DISCOVER=off does not select a multicast endpoint")
        }
        None => bail!("WW_DISCOVER endpoint must be an IPv4 multicast address with a nonzero port"),
    }
}

/// Whether the effective kernel root contains an operator-selected discovery
/// entry at the same relative path PID0 uses. Missing entries keep stock
/// discovery inactive; other lookup errors fail closed. Any resolved entry
/// counts as present so PID0 can apply its opt-out/invalid-component ordering.
pub async fn discovery_component_present(root: &cell::vfs::CidTree) -> anyhow::Result<bool> {
    const COMPONENT_PATH: &str = "boot/discovery.wasm";
    match root.resolve_path(COMPONENT_PATH).await {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.downcast_ref::<cell::vfs::ResolveError>(),
                Some(cell::vfs::ResolveError::NoEntry | cell::vfs::ResolveError::NotDirectory)
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error.context("resolve /boot/discovery.wasm activation")),
    }
}

/// Owns the root Membrane discovery capabilities for one kernel generation.
///
/// The two clients are weak references to the views. The runtime itself keeps
/// the views alive and owns the local observer, multicast Topics and Host event
/// drivers until shutdown or epoch retirement.
pub struct HostDiscovery {
    view: Option<Rc<InterfaceView>>,
    connectivity: Option<Rc<ConnectivityView>>,
    stop: CancellationToken,
    interface_task: Option<JoinHandle<()>>,
    connectivity_task: Option<JoinHandle<()>>,
}

impl HostDiscovery {
    /// Start one generation on the current LocalSet. The epoch must be the
    /// exact channel and sequence used by the root Membrane generation.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn start(
        epoch: authority::EpochGuard,
        network_state: NetworkState,
        dialer: DiscoveryDialer,
        config: HostDiscoveryConfig,
    ) -> Result<Self> {
        Self::start_with_driver(
            epoch,
            network_state,
            dialer,
            config,
            |manager, stop, view, state, endpoint, limits, dialer, local_peer_id| async move {
                let result = manager
                    .watch_multicast(stop, view, state, endpoint, limits, move |generation| {
                        Rc::new(DiscoverySink::new(
                            generation,
                            local_peer_id,
                            dialer.clone(),
                        ))
                    })
                    .await;
                if let Err(error) = result {
                    tracing::warn!(%error, "Host discovery interface observer exited");
                }
            },
        )
    }

    /// Non-Unix platforms keep the views and connectivity driver but do not
    /// install a platform interface observer.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn start(
        epoch: authority::EpochGuard,
        network_state: NetworkState,
        dialer: DiscoveryDialer,
        config: HostDiscoveryConfig,
    ) -> Result<Self> {
        Self::start_with_driver(
            epoch,
            network_state,
            dialer,
            config,
            |_, _, _, _, _, _, _, _| async {},
        )
    }

    /// Qualification seam for supplying a deterministic interface driver while
    /// retaining the production runtime's views, connectivity driver, epoch
    /// scope and shutdown lifecycle. Production callers use [`Self::start`].
    #[doc(hidden)]
    pub fn start_with_driver<F, Fut>(
        epoch: authority::EpochGuard,
        network_state: NetworkState,
        dialer: DiscoveryDialer,
        config: HostDiscoveryConfig,
        driver: F,
    ) -> Result<Self>
    where
        F: FnOnce(
                InterfaceManager,
                CancellationToken,
                Rc<InterfaceView>,
                NetworkState,
                SocketAddrV4,
                DatagramLimits,
                DiscoveryDialer,
                PeerId,
            ) -> Fut
            + 'static,
        Fut: std::future::Future<Output = ()> + 'static,
    {
        ensure!(
            usize::from(config.view_limit.get()) >= config.max_owners.get(),
            "published interface limit must cover the owner limit"
        );
        ensure!(
            config.endpoint.ip().is_multicast() && config.endpoint.port() != 0,
            "discovery endpoint must be IPv4 multicast with a nonzero port"
        );
        let local_peer_id = PeerId::from_bytes(network_state.local_peer_id())
            .context("invalid Host peer id for discovery")?;
        let view = InterfaceView::new(epoch.clone(), config.view_limit);
        let connectivity = ConnectivityView::new(epoch.clone());
        connectivity
            .set(network_state.connected_compatible())
            .context("initialize discovery connectivity")?;

        let stop = CancellationToken::new();
        let connection_view = Rc::downgrade(&connectivity);
        let connection_state = network_state.clone();
        let connectivity_task = tokio::task::spawn_local(rpc::local_tasks::track(async move {
            ConnectivityView::drive(connection_view, connection_state).await;
        }));

        let manager = InterfaceManager::new(epoch, config.max_assignments, config.max_owners);
        let interface_future = driver(
            manager,
            stop.clone(),
            view.clone(),
            network_state,
            config.endpoint,
            config.limits,
            dialer,
            local_peer_id,
        );
        let interface_task = Some(tokio::task::spawn_local(rpc::local_tasks::track(
            interface_future,
        )));

        Ok(Self {
            view: Some(view),
            connectivity: Some(connectivity),
            stop,
            interface_task,
            connectivity_task: Some(connectivity_task),
        })
    }

    /// Build the root Membrane extras for this generation.
    pub fn named_capabilities(&self) -> capnp::Result<NamedCapabilities> {
        let view = self
            .view
            .as_ref()
            .ok_or_else(|| capnp::Error::disconnected("discovery runtime closed".into()))?;
        let connectivity = self
            .connectivity
            .as_ref()
            .ok_or_else(|| capnp::Error::disconnected("discovery runtime closed".into()))?;
        NamedCapabilities::try_from_pairs([
            ("discovery.interfaces", view.client().client),
            ("discovery.connectivity", connectivity.client().client),
        ])
    }

    /// Cancel drivers, join interface workers, and release both views so
    /// retained clients observe immediate revocation/disconnection.
    pub async fn shutdown(mut self) {
        self.stop.cancel();
        if let Some(task) = self.interface_task.take() {
            if let Err(error) = task.await {
                tracing::warn!(%error, "Host discovery interface task exited");
            }
        }
        // The interface task owned the remaining view clones. Clearing and
        // dropping the owner revokes every published entry and closes the view.
        if let Some(view) = self.view.take() {
            let _ = view.clear();
            drop(view);
        }
        // ConnectivityView::drive holds only a weak reference; dropping the
        // owner closes its stop channel and lets the task exit.
        self.connectivity.take();
        if let Some(task) = self.connectivity_task.take() {
            if let Err(error) = task.await {
                tracing::warn!(%error, "Host discovery connectivity task exited");
            }
        }
    }
}

impl Drop for HostDiscovery {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(view) = self.view.as_ref() {
            // Revoke published entries synchronously even if the tracked
            // driver is not polled again before LocalSet teardown.
            let _ = view.clear();
        }
        // Leave the tracked tasks to observe cancellation and finish their
        // shutdown on the LocalSet; dropping views closes retained clients.
        self.view.take();
        self.connectivity.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_limits_cover_the_owner_capacity() {
        let config = HostDiscoveryConfig::default();
        assert!(usize::from(config.view_limit.get()) >= config.max_owners.get());
        assert_eq!(config.endpoint, DEFAULT_DISCOVERY_ENDPOINT);
        assert_eq!(config.limits.ingress.payload_bytes, 512);
    }

    #[test]
    fn endpoint_validation_rejects_non_multicast_and_zero_port() {
        assert_eq!(
            parse_endpoint("228.8.8.8:8822").unwrap(),
            DEFAULT_DISCOVERY_ENDPOINT
        );
        for invalid in [
            "",
            "off",
            "192.168.1.1:8822",
            "228.8.8.8:0",
            "[ff02::1]:8822",
            "not-an-endpoint",
        ] {
            assert!(parse_endpoint(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            parse_shared_endpoint(DEFAULT_DISCOVERY_ENDPOINT_TEXT),
            Some(DiscoveryEndpoint::Multicast(DEFAULT_DISCOVERY_ENDPOINT))
        );
    }

    #[test]
    fn activation_matches_pid0_absence_default_override_and_opt_out() {
        assert!(matches!(
            HostDiscoveryActivation::for_value(false, Some("not an endpoint")).unwrap(),
            HostDiscoveryActivation::Absent
        ));
        assert!(matches!(
            HostDiscoveryActivation::for_value(false, Some("off")).unwrap(),
            HostDiscoveryActivation::Absent
        ));
        let default = HostDiscoveryActivation::for_value(true, None).unwrap();
        assert!(matches!(
            default,
            HostDiscoveryActivation::Multicast(config)
                if config.endpoint == DEFAULT_DISCOVERY_ENDPOINT
        ));
        assert_eq!(default.discovery_env().unwrap(), "228.8.8.8:8822");
        let override_value =
            HostDiscoveryActivation::for_value(true, Some(" 239.1.2.3:1234 ")).unwrap();
        assert!(matches!(
            override_value,
            HostDiscoveryActivation::Multicast(config)
                if config.endpoint == "239.1.2.3:1234".parse().unwrap()
        ));
        assert_eq!(override_value.discovery_env().unwrap(), "239.1.2.3:1234");
        for off in ["off", "OFF", " off "] {
            let disabled = HostDiscoveryActivation::for_value(true, Some(off)).unwrap();
            assert!(matches!(disabled, HostDiscoveryActivation::Disabled));
            assert_eq!(disabled.discovery_env().unwrap(), "off");
            assert!(disabled.config().is_none());
        }
        assert!(HostDiscoveryActivation::for_value(true, Some("192.0.2.1:8822")).is_err());
    }

    #[tokio::test]
    async fn named_extras_are_exactly_the_two_discovery_capabilities_and_retire() {
        use authority::{Epoch, EpochGuard};
        use tokio::sync::watch;

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (epochs, receiver) = watch::channel(Epoch::zero());
                let epoch = EpochGuard {
                    issued_seq: 0,
                    receiver,
                };
                let view = InterfaceView::new(epoch.clone(), 2.try_into().unwrap());
                let connectivity = ConnectivityView::new(epoch.clone());
                let runtime = HostDiscovery {
                    view: Some(view.clone()),
                    connectivity: Some(connectivity.clone()),
                    stop: CancellationToken::new(),
                    interface_task: None,
                    connectivity_task: None,
                };
                let caps = runtime.named_capabilities().unwrap();
                let names: Vec<_> = caps.iter().map(|entry| entry.name()).collect();
                assert_eq!(names, ["discovery.interfaces", "discovery.connectivity"]);
                assert!(caps.iter().all(|entry| !entry.name().starts_with("auth.")));
                let epoch_tx = epochs;
                epoch_tx.send_modify(|epoch| epoch.seq += 1);
                assert!(view.client().watch_request().send().promise.await.is_err());
                assert!(connectivity
                    .client()
                    .watch_request()
                    .send()
                    .promise
                    .await
                    .is_err());
                runtime.shutdown().await;
                drop(view);
                drop(connectivity);
            })
            .await;
    }

    #[tokio::test]
    async fn abrupt_drop_revokes_retained_clients() {
        use authority::{Epoch, EpochGuard};
        use tokio::sync::watch;

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_epochs, receiver) = watch::channel(Epoch::zero());
                let epoch = EpochGuard {
                    issued_seq: 0,
                    receiver,
                };
                let view = InterfaceView::new(epoch.clone(), 2.try_into().unwrap());
                let connectivity = ConnectivityView::new(epoch);
                let interface_client = view.client();
                let connectivity_client = connectivity.client();
                let runtime = HostDiscovery {
                    view: Some(view),
                    connectivity: Some(connectivity),
                    stop: CancellationToken::new(),
                    interface_task: None,
                    connectivity_task: None,
                };
                drop(runtime);
                assert!(interface_client
                    .watch_request()
                    .send()
                    .promise
                    .await
                    .is_err());
                assert!(connectivity_client
                    .watch_request()
                    .send()
                    .promise
                    .await
                    .is_err());
            })
            .await;
    }
}
