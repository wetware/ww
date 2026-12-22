//! Test PID0 supplies this service to the custom bootstrap. Under stock PID0
//! the policy creates its own shared service.
use crate::fixture_capnp::{leaf, service};
use capnp::capability::Rc;
use std::cell::Cell;

pub(super) fn service() -> service::Client {
    let leaf = capnp_rpc::new_client(Leaf(Cell::new(7)));
    capnp_rpc::new_client(Service(leaf))
}

struct Leaf(Cell<u32>);

impl leaf::Server for Leaf {
    async fn read(
        self: Rc<Self>,
        _: leaf::ReadParams,
        mut results: leaf::ReadResults,
    ) -> capnp::Result<()> {
        results.get().set_value(self.0.get());
        Ok(())
    }

    async fn write(
        self: Rc<Self>,
        params: leaf::WriteParams,
        _: leaf::WriteResults,
    ) -> capnp::Result<()> {
        self.0.set(params.get()?.get_value());
        Ok(())
    }
}

struct Service(leaf::Client);

impl service::Server for Service {
    async fn open(
        self: Rc<Self>,
        _: service::OpenParams,
        mut results: service::OpenResults,
    ) -> capnp::Result<()> {
        results.get().set_leaf(self.0.clone());
        Ok(())
    }
}
