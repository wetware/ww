//! Recognition only. Never return the inner hook or bypass a guard.
use super::membrane_state_of;
use capnp::capability::{FromClientHook, FromServer};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

/// Like CapabilityServerSet, but permits multiple server implementations for
/// one generated interface and recognizes handback under our own membranes.
pub struct LocalServers<C> {
    servers: HashMap<usize, Weak<dyn std::any::Any>>,
    next_gc: usize,
    client: std::marker::PhantomData<C>,
}

impl<C: FromClientHook> Default for LocalServers<C> {
    fn default() -> Self {
        Self {
            servers: HashMap::new(),
            next_gc: 64,
            client: std::marker::PhantomData,
        }
    }
}

impl<C: FromClientHook> LocalServers<C> {
    pub fn new_client<S: 'static>(&mut self, server: Rc<S>) -> C
    where
        C: FromServer<S>,
    {
        if self.servers.len() >= self.next_gc {
            self.servers.retain(|_, server| server.strong_count() > 0);
            self.next_gc = self.servers.len().saturating_mul(2).max(64);
        }
        let client: C = capnp_rpc::new_client_from_rc(server.clone());
        let key = client.as_client_hook().get_ptr();
        let server: Rc<dyn std::any::Any> = server;
        self.servers.insert(key, Rc::downgrade(&server));
        client
    }

    /// The caller resolves promises before testing the exact settled client.
    /// No identity propagates to arbitrary proxies, results or sibling grants.
    pub fn contains(&self, client: &C) -> bool {
        let mut hook = client.as_client_hook().add_ref();
        while let Some(state) = membrane_state_of(&*hook) {
            hook = state.inner.add_ref();
        }
        hook.get_brand() == 0
            && self
                .servers
                .get(&hook.get_ptr())
                .is_some_and(|s| s.strong_count() > 0)
    }
}
