//! Synchronous retirement on the observer's LocalSet, before worker joins.
use super::{Generation, InterfaceManager};
use authority::discovery_capnp::candidate_sink;
use rpc::topic::datagram::{DatagramTopic, InterfaceView};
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
        let index = generation.interface.index;
        let stop = topic.cancellation_token();
        {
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
        }
        let _serving = Serving(self, &generation);
        tokio::select! {
            _ = generation.cancelled() => {},
            _ = stop.cancelled() => {},
        }
        Ok(())
    }

    /// Refresh listener metadata for one live interface without replacing
    /// its grants. Returns the revision after the visible list changes.
    pub fn update_listeners(
        &self,
        index: NonZeroU32,
        listen_suffixes: &[Vec<u8>],
    ) -> capnp::Result<u64> {
        let active = self.active.borrow();
        if let Some(publication) = active.get(&index) {
            publication
                .view
                .check_epoch(&publication.generation.epoch)?;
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
                    .serve(generation, view, link.topic(), sink, &[])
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
