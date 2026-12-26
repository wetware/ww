//! Operator-supplied test PID0 overlay.
//!
//! This is test-only composition. It preserves the existing `/status` route
//! and delegates `network.http.listener` plus a pre-bound handler Executor to
//! one ordinary compositor Cell. It is not stock application provisioning and
//! does not change production PID0.

use std::sync::Mutex;

use capnp::capability::Rc;
use serde::Deserialize;
use system::system_capnp::{executor, http_listener, membrane, process, runtime, stat};

mod kernel_runtime {
    wit_bindgen::generate!({
        path: "../../../../std/kernel/wit",
        world: "pid0",
        generate_all,
    });
}

use kernel_runtime::exports::wetware::kernel_runtime::boot::{BootError, Guest as BootGuest};

type Membrane = membrane::Client;

const CONFIG_PATH: &str = "/etc/tidepool-http.json";
const STATUS_COMPONENT_PATH: &str = "/bin/status.wasm";

#[derive(Deserialize)]
struct Config {
    compositor: String,
    handler: String,
    prefix: String,
    #[serde(default)]
    replace: bool,
}

fn failed(error: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(error.to_string())
}

async fn load(
    runtime: &runtime::Client,
    root: &str,
    path: &str,
) -> capnp::Result<executor::Client> {
    let path = guest_path(root, path);
    let bytes = std::fs::read(&path).map_err(|error| failed(format!("{path}: {error}")))?;
    system::load_bytecode(runtime, &bytes).await
}

fn guest_path(root: &str, path: &str) -> String {
    if root == "/" {
        path.to_string()
    } else {
        format!(
            "{}/{}",
            root.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }
}

async fn wait_ready(child: &process::Client) -> capnp::Result<()> {
    let stream = child
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut remaining = b"registered\n".as_slice();
    while !remaining.is_empty() {
        let mut read = stream.read_request();
        read.get().set_max_bytes(remaining.len() as u32);
        let response = read.send().promise.await?;
        let bytes = response.get()?.get_data()?;
        if bytes.is_empty() {
            return Err(failed("compositor exited before registration"));
        }
        if bytes.len() > remaining.len() || &remaining[..bytes.len()] != bytes {
            return Err(failed("invalid compositor readiness signal"));
        }
        remaining = &remaining[bytes.len()..];
    }
    Ok(())
}

struct StatusMembrane {
    peer_id: Vec<u8>,
    stat: stat::Client,
}

impl membrane::Server for StatusMembrane {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut graft = results.get();
        graft.set_peer_id(&self.peer_id);
        graft.set_stat(self.stat.clone());
        Ok(())
    }
}

async fn install_status_route(
    peer_id: Vec<u8>,
    stat: stat::Client,
    listener: http_listener::Client,
    executor: executor::Client,
) -> capnp::Result<()> {
    let membrane: Membrane = capnp_rpc::new_client(StatusMembrane { peer_id, stat });
    let mut listen = listener.listen_request();
    listen.get().set_executor(executor);
    listen.get().set_prefix("/status");
    listen.get().set_membrane(membrane);
    listen.send().promise.await?;
    Ok(())
}

struct CompositorGrant {
    peer_id: Vec<u8>,
    listener: http_listener::Client,
    handler: executor::Client,
    shadow: Option<executor::Client>,
}

impl membrane::Server for CompositorGrant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        let mut network = grant.reborrow().init_network();
        let mut http = network.reborrow().init_http();
        http.set_listener(self.listener.clone());
        let mut extras = grant.init_extras(1 + u32::from(self.shadow.is_some()));
        let mut handler = extras.reborrow().get(0);
        handler.set_name("handler.executor");
        handler
            .init_cap()
            .set_as_capability(self.handler.client.clone().hook);
        if let Some(shadow) = &self.shadow {
            let mut export = extras.get(1);
            export.set_name("shadow.executor");
            export
                .init_cap()
                .set_as_capability(shadow.client.clone().hook);
        }
        Ok(())
    }
}

async fn install_services(membrane: &Membrane) -> capnp::Result<process::Client> {
    let response = membrane.graft_request().send().promise.await?;
    let graft = response.get()?;
    if !graft.has_peer_id() {
        return Err(failed("Membrane.graft omitted peerId"));
    }
    let peer_id = graft.get_peer_id()?.to_vec();
    if peer_id.is_empty() {
        return Err(failed("Membrane.graft returned empty peerId"));
    }
    let http = graft.get_network()?.get_http();
    if !http.has_listener() {
        return Err(failed(
            "test overlay requires the Host --http-listen capability",
        ));
    }
    let listener = http.get_listener()?;
    let runtime = graft.get_runtime()?;
    let root = std::env::var("WW_ROOT").map_err(failed)?;
    let config_path = guest_path(&root, CONFIG_PATH);
    let config_bytes =
        std::fs::read(&config_path).map_err(|error| failed(format!("{config_path}: {error}")))?;
    let config: Config = serde_json::from_slice(&config_bytes)
        .map_err(|error| failed(format!("{config_path}: {error}")))?;

    let status_executor = load(&runtime, &root, STATUS_COMPONENT_PATH).await?;
    install_status_route(
        peer_id.clone(),
        graft.get_stat()?,
        listener.clone(),
        status_executor.clone(),
    )
    .await?;

    let handler = load(&runtime, &root, &config.handler).await?;
    let compositor = load(&runtime, &root, &config.compositor).await?;
    let shadow = config.replace.then_some(status_executor);
    let grant: Membrane = capnp_rpc::new_client(CompositorGrant {
        peer_id,
        listener,
        handler,
        shadow,
    });
    let mut spawn = compositor.spawn_request();
    let mut params = spawn.get();
    params.set_membrane(grant);
    let mut args = params.init_args(2);
    args.set(0, "tidepool-compositor");
    args.set(1, config.prefix.as_str());
    let child = spawn.send().promise.await?.get()?.get_process()?;
    wait_ready(&child).await?;
    Ok(child)
}

static SESSION: Mutex<Option<system::PreparedSession>> = Mutex::new(None);

struct Kernel;

impl BootGuest for Kernel {
    async fn initialize() -> Result<(), BootError> {
        let session = system::prepare_session(|membrane: Membrane| async move {
            let child = install_services(&membrane).await?;
            let application = async move {
                // Retain the owning compositor Process for the Host generation.
                let _child = child;
                std::future::pending::<capnp::Result<()>>().await
            };
            Ok(application)
        })
        .await
        .map_err(|error| BootError {
            code: 1,
            message: error.to_string(),
        })?;
        *SESSION.lock().unwrap() = Some(session);
        Ok(())
    }
}

kernel_runtime::export!(Kernel with_types_in kernel_runtime);

impl system::Guest for Kernel {
    async fn run() -> Result<(), ()> {
        let session = SESSION.lock().unwrap().take().ok_or(())?;
        session.run().await.map_err(|_| ())
    }
}

system::export!(Kernel);
