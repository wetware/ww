//! Generic test compositor: register route prefixes through an explicitly
//! delegated `HttpListener` with a pre-bound handler Executor.

use std::io::Write;

use capnp::capability::Rc;
use system::system_capnp::{executor, http_listener, membrane};
use system::{ExtraError, Guest};

const HANDLER_EXECUTOR: &str = "handler.executor";
const SHADOW_EXECUTOR: &str = "shadow.executor";

struct RequestMembrane {
    peer_id: Vec<u8>,
}

impl membrane::Server for RequestMembrane {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(&self.peer_id);
        Ok(())
    }
}

fn failed(error: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(error.to_string())
}

async fn listen(
    listener: &http_listener::Client,
    executor: &executor::Client,
    prefix: &str,
    membrane: &membrane::Client,
) -> capnp::Result<()> {
    let mut request = listener.listen_request();
    request.get().set_executor(executor.clone());
    request.get().set_prefix(prefix);
    request.get().set_membrane(membrane.clone());
    request.send().promise.await?;
    Ok(())
}

async fn run_compositor(membrane: membrane::Client) -> capnp::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let prefix = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| failed("missing route prefix argument"))?;
    let response = membrane.graft_request().send().promise.await?;
    let grant = response.get()?;
    if !grant.has_peer_id() {
        return Err(failed("Membrane.graft omitted peerId"));
    }
    let peer_id = grant.get_peer_id()?.to_vec();
    if peer_id.is_empty() {
        return Err(failed("Membrane.graft returned empty peerId"));
    }
    if grant.has_runtime()
        || grant.has_stat()
        || grant.has_identity()
        || grant.has_authority()
        || grant.has_routing()
    {
        return Err(failed(
            "compositor received authority outside its narrow grant",
        ));
    }
    let network = grant.get_network()?;
    if network.get_stream().has_listener()
        || network.get_stream().has_dialer()
        || network.get_vat().has_listener()
        || network.get_vat().has_dialer()
    {
        return Err(failed("compositor received non-HTTP network authority"));
    }
    let http = network.get_http();
    if http.has_dialer() {
        return Err(failed("compositor received an HTTP dialer"));
    }
    let listener = http.get_listener()?;
    let extras = grant.get_extras()?;
    let handler: executor::Client = system::get_extra(&extras, HANDLER_EXECUTOR)?;
    let shadow: Option<executor::Client> = match system::get_extra(&extras, SHADOW_EXECUTOR) {
        Ok(executor) => Some(executor),
        Err(ExtraError::NotFound { .. }) => None,
        Err(error) => return Err(error.into()),
    };

    let request_membrane: membrane::Client = capnp_rpc::new_client(RequestMembrane { peer_id });
    if let Some(shadow) = shadow.as_ref() {
        listen(&listener, shadow, prefix, &request_membrane).await?;
    }
    listen(&listener, &handler, prefix, &request_membrane).await?;

    let mut output = std::io::stdout();
    output
        .write_all(b"registered\n")
        .map_err(|error| failed(format!("stdout: {error}")))?;
    output
        .flush()
        .map_err(|error| failed(format!("stdout flush: {error}")))?;

    // Keep the RPC session and its exported request Membrane alive until the
    // Host generation ends. The test PID0 retains this Process.
    let _keep = (listener, handler, shadow, request_membrane);
    std::future::pending::<()>().await;
    Ok(())
}

struct Compositor;

impl Guest for Compositor {
    async fn run() -> Result<(), ()> {
        system::run(run_compositor).await.map_err(|error| {
            eprintln!("tidepool test compositor: {error}");
        })
    }
}

system::export!(Compositor);
