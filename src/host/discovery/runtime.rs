//! Production Host composition for discovery interface and connectivity grants.
//!
//! One runtime is owned by each kernel generation. It observes IPv4 interface
//! changes, opens one multicast Datagram Topic per eligible generation, and
//! exports the two root Membrane extras consumed by PID0. Dropping or shutting
//! the runtime retires the views and joins its local tasks.

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    num::{NonZeroU16, NonZeroUsize},
    rc::Rc,
};

use anyhow::{ensure, Context, Result};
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
    pub fn from_env() -> Result<Self> {
        let endpoint = match std::env::var("WW_DISCOVER") {
            Ok(value) => parse_endpoint(&value)?,
            Err(std::env::VarError::NotPresent) => DEFAULT_DISCOVERY_ENDPOINT,
            Err(error) => return Err(error).context("read WW_DISCOVER"),
        };
        Ok(Self {
            endpoint,
            ..Self::default()
        })
    }
}

/// Parse and validate an IPv4 multicast endpoint with a nonzero port.
pub fn parse_endpoint(value: &str) -> Result<SocketAddrV4> {
    let endpoint: SocketAddrV4 = value
        .parse()
        .with_context(|| format!("invalid WW_DISCOVER endpoint '{value}'"))?;
    ensure!(
        endpoint.ip().is_multicast() && endpoint.port() != 0,
        "WW_DISCOVER endpoint must be an IPv4 multicast address with a nonzero port"
    );
    Ok(endpoint)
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
    pub fn start(
        epoch: authority::EpochGuard,
        network_state: NetworkState,
        dialer: DiscoveryDialer,
        config: HostDiscoveryConfig,
    ) -> Result<Self> {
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

        let interface_task = {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let manager =
                    InterfaceManager::new(epoch, config.max_assignments, config.max_owners);
                let manager_view = view.clone();
                let manager_state = network_state;
                let manager_stop = stop.clone();
                let endpoint = config.endpoint;
                let limits = config.limits;
                Some(tokio::task::spawn_local(rpc::local_tasks::track(
                    async move {
                        let result = manager
                            .watch_multicast(
                                manager_stop,
                                manager_view,
                                manager_state,
                                endpoint,
                                limits,
                                move |generation| {
                                    Rc::new(DiscoverySink::new(
                                        generation,
                                        local_peer_id,
                                        dialer.clone(),
                                    ))
                                },
                            )
                            .await;
                        if let Err(error) = result {
                            tracing::warn!(
                                %error,
                                "Host discovery interface observer exited"
                            );
                        }
                    },
                )))
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let _ = (
                    epoch,
                    config.max_assignments,
                    config.max_owners,
                    network_state,
                    dialer,
                    local_peer_id,
                );
                None
            }
        };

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
        // The interface task owned the remaining view clones. Dropping the
        // owner here revokes every published entry and closes InterfaceView.
        self.view.take();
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
            // A cancelled future may not poll its aborted driver before the
            // LocalSet drops. Revoke published entries synchronously now.
            let _ = view.clear();
        }
        if let Some(task) = self.interface_task.take() {
            task.abort();
        }
        if let Some(task) = self.connectivity_task.take() {
            task.abort();
        }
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
            "192.168.1.1:8822",
            "228.8.8.8:0",
            "[ff02::1]:8822",
            "not-an-endpoint",
        ] {
            assert!(parse_endpoint(invalid).is_err(), "{invalid}");
        }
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
}
