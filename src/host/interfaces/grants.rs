//! Synchronous retirement on the observer's LocalSet, before worker joins.
use super::{Generation, InterfaceManager};
use authority::discovery_capnp::candidate_sink;
use rpc::topic::datagram::{DatagramTopic, InterfaceView};
use rpc::NetworkState;
use std::{cell::RefCell, collections::BTreeMap, num::NonZeroU32, rc::Rc, sync::Arc};
use tokio_util::sync::CancellationToken;

struct Publication {
    generation: Arc<Generation>,
    view: Rc<InterfaceView>,
    key: u64,
    stop: CancellationToken,
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.stop.cancel();
        // An expired epoch or exhausted revision already denies every call.
        let _ = self.view.withdraw(self.key);
    }
}

/// Host-only publication handle for this manager. At most one grant pair
/// per live slot. Cloning the handle does not extend any generation.
#[derive(Clone, Default)]
pub struct InterfaceGrants {
    pub(super) identity: Arc<()>,
    active: Rc<RefCell<BTreeMap<NonZeroU32, Publication>>>,
}

impl InterfaceManager {
    pub fn grants(&self) -> InterfaceGrants {
        self.grants.clone()
    }
}

// Cancellation of the service future must also withdraw its grants when
// the enclosing owner is still joining resources or unwinds.
struct Serving<'a>(&'a InterfaceGrants, &'a Generation);

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        self.1.stop.cancel();
        self.0.prune();
    }
}

impl InterfaceGrants {
    pub(super) fn prune(&self) {
        self.active
            .borrow_mut()
            .retain(|_, entry| entry.generation.is_live());
    }

    fn register<S: candidate_sink::Server>(
        &self,
        generation: &Arc<Generation>,
        view: Rc<InterfaceView>,
        topic: &DatagramTopic,
        sink: Rc<S>,
        listen_suffixes: &[Vec<u8>],
    ) -> capnp::Result<(u64, CancellationToken)> {
        let index = generation.interface.index;
        let stop = topic.cancellation_token();
        if !Arc::ptr_eq(&generation.manager, &self.identity) || !generation.is_live() {
            return Err(capnp::Error::disconnected(
                "inactive interface generation".into(),
            ));
        }
        view.check_epoch(&generation.epoch)?;
        let mut active = self.active.borrow_mut();
        if active.contains_key(&index) {
            return Err(capnp::Error::overloaded(
                "interface already published".into(),
            ));
        }
        let key = view.publish(None, topic, sink, listen_suffixes)?;
        active.insert(
            index,
            Publication {
                generation: generation.clone(),
                view,
                key,
                stop: stop.clone(),
            },
        );
        Ok((key, stop))
    }

    /// The caller owns a dedicated Topic and must join it after this returns.
    /// The sink must enforce this generation's candidate admission policy.
    pub async fn serve<S: candidate_sink::Server>(
        &self,
        generation: Arc<Generation>,
        view: Rc<InterfaceView>,
        topic: &DatagramTopic,
        sink: Rc<S>,
        listen_suffixes: &[Vec<u8>],
    ) -> capnp::Result<()> {
        let (_, stop) = self.register(&generation, view, topic, sink, listen_suffixes)?;
        let _serving = Serving(self, &generation);
        tokio::select! {
            _ = generation.cancelled() => {},
            _ = stop.cancelled() => {},
        }
        Ok(())
    }

    /// Serve one generation with listener suffixes derived from the Host's
    /// actual bound listeners. Listener-only changes refresh metadata without
    /// replacing the generation, grants or subscriptions.
    pub async fn serve_host<S: candidate_sink::Server>(
        &self,
        generation: Arc<Generation>,
        view: Rc<InterfaceView>,
        topic: &DatagramTopic,
        sink: Rc<S>,
        network_state: &NetworkState,
    ) -> capnp::Result<()> {
        let local = generation.interface().local;
        let mut listeners = network_state.subscribe_listeners();
        let suffixes = network_state.listen_suffixes(local).await;
        let (_, stop) = self.register(&generation, view, topic, sink, &suffixes)?;
        let _serving = Serving(self, &generation);
        loop {
            tokio::select! {
                _ = generation.cancelled() => break,
                _ = stop.cancelled() => break,
                changed = listeners.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let suffixes = network_state.listen_suffixes(local).await;
                    if self.update_listeners(&generation, &suffixes).is_err() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Refresh listener metadata for one live generation without replacing
    /// its grants. An old generation cannot update a replacement at the same
    /// interface index. Returns the revision after the visible list changes.
    pub fn update_listeners(
        &self,
        generation: &Arc<Generation>,
        listen_suffixes: &[Vec<u8>],
    ) -> capnp::Result<u64> {
        let index = generation.interface.index;
        let active = self.active.borrow();
        if let Some(publication) = active.get(&index) {
            publication
                .view
                .check_epoch(&publication.generation.epoch)?;
            if !Arc::ptr_eq(&publication.generation, generation) {
                return Err(rpc::revoked_error("interface retired"));
            }
            if publication.generation.is_live() {
                return publication
                    .view
                    .update_listeners(publication.key, listen_suffixes);
            }
        }
        drop(active);
        self.prune();
        Err(rpc::revoked_error("interface retired"))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl InterfaceManager {
    /// Opt-in driver. On observer failure the caller may start a fresh manager
    /// with the same view after this future has joined every owner.
    pub async fn watch_multicast<S: candidate_sink::Server>(
        self,
        shutdown: CancellationToken,
        view: Rc<InterfaceView>,
        network_state: NetworkState,
        group: std::net::SocketAddrV4,
        limits: rpc::topic::datagram::DatagramLimits,
        make_sink: impl Fn(Arc<Generation>) -> Rc<S> + 'static,
    ) -> std::io::Result<()> {
        if let Err(error) = view.check_epoch(&self.epoch) {
            self.shutdown().await.map_err(std::io::Error::other)?;
            return Err(std::io::Error::other(error));
        }
        let grants = self.grants();
        let make_sink = Rc::new(make_sink);
        self.watch(shutdown, move |generation| {
            let grants = grants.clone();
            let view = view.clone();
            let network_state = network_state.clone();
            let make_sink = make_sink.clone();
            async move {
                let interface = generation.interface();
                let link = match crate::host::multicast::MulticastTopic::open(
                    group.to_string(),
                    interface,
                    group,
                    generation.epoch.clone(),
                    limits,
                ) {
                    Ok(link) => link,
                    Err(error) => {
                        tracing::warn!(?interface, %error, "cannot open discovery multicast");
                        return;
                    }
                };
                let sink = make_sink(generation.clone());
                if let Err(error) = grants
                    .serve_host(generation, view, link.topic(), sink, &network_state)
                    .await
                {
                    tracing::warn!(?interface, %error, "cannot publish discovery grants");
                }
                if let Err(error) = link.shutdown().await {
                    tracing::warn!(?interface, %error, "discovery multicast exited");
                }
            }
        })
        .await
    }
}
