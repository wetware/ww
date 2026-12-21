//! Two distinct test Cells. Only the driver links the production stage runner.
use glia_stdio::failed;
#[cfg(feature = "tool")]
use glia_stdio::stdio;
use glia_stdio::write;
use system::{system_capnp::membrane, Guest};
#[cfg(feature = "tool")]
use wit_bindgen::StreamResult;

#[cfg(not(feature = "tool"))]
mod driver;
#[cfg(feature = "tool")]
mod tool;

struct Fixture;
impl Guest for Fixture {
    async fn run() -> Result<(), ()> {
        #[cfg(not(feature = "tool"))]
        use driver::run;
        #[cfg(feature = "tool")]
        use tool::run;

        let guard = system::CompletionGuard::new();
        let done = guard.clone();
        let result = system::run(move |grants| async move {
            run(grants, std::env::args().nth(1).unwrap()).await?;
            done.complete();
            Ok(())
        })
        .await
        .and_then(|_| guard.require("fixture"));
        result.map_err(|error| eprintln!("{error}"))
    }
}
system::export!(Fixture);

// Successful grafts must withhold every service. Check this in the guest,
// including the transport probe, independently of the Host observer.
async fn restricted(
    grants: &membrane::Client,
    count: u32,
) -> capnp::Result<capnp::capability::Response<membrane::graft_results::Owned>> {
    let reply = grants.graft_request().send().promise.await?;
    let g = reply.get()?;
    if g.get_peer_id()?.is_empty()
        || g.has_runtime()
        || g.has_identity()
        || g.has_authority()
        || g.has_stat()
        || g.has_network()
        || g.has_routing()
        || g.get_extras()?.len() != count
    {
        return Err(failed("unexpected graft"));
    }
    Ok(reply)
}
