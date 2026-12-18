//! Exercise the delegated reference inside another ordinary Cell.
use crate::{
    failed,
    fixture_capnp::{delegate, service},
};
use ::membrane::{call_failure_code, CallFailureCode};
use system::system_capnp::membrane;

struct Delegate(membrane::Client);

impl delegate::Server for Delegate {
    async fn check(
        self: capnp::capability::Rc<Self>,
        _: delegate::CheckParams,
        mut results: delegate::CheckResults,
    ) -> capnp::Result<()> {
        let response = self.0.graft_request().send().promise.await?;
        let grant = response.get()?;
        let extras = grant.get_extras()?;
        if grant.has_stat()
            || grant.has_runtime()
            || grant.has_identity()
            || grant.has_network()
            || grant.has_routing()
            || grant.has_authority()
            || extras.len() != 1
        {
            return Err(failed("unexpected delegated authority"));
        }
        let service: service::Client = system::get_extra(&extras, "service")?;
        let leaf = service
            .open_request()
            .send()
            .promise
            .await?
            .get()?
            .get_leaf()?;
        let value = leaf.read_request().send().promise.await?.get()?.get_value();
        match leaf.write_request().send().promise.await {
            Err(error) if call_failure_code(&error) == Some(CallFailureCode::PermissionDenied) => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(failed("delegate wrote through read-only service")),
        }
        results.get().set_value(value);
        results.get().set_leaf(leaf);
        Ok(())
    }
}

pub(super) async fn run() -> capnp::Result<()> {
    let (send, receive) = futures_channel::oneshot::channel();
    let export: delegate::Client = capnp_rpc::new_future_client(async move {
        let session = receive
            .await
            .map_err(|_| failed("missing delegated session"))?;
        Ok(capnp_rpc::new_client(Delegate(session)))
    });
    system::serve(export.client, |session: membrane::Client| async move {
        send.send(session)
            .map_err(|_| failed("delegate export dropped"))?;
        std::future::pending().await
    })
    .await
}
