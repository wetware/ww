//! Rust PID0 for the shipped Wetware production composition.
//!
//! One PID0 instance grafts the capabilities it needs, installs the status
//! component at `/status`, and supervises the selected policy Cell. When
//! `/boot/discovery.wasm` exists under `WW_ROOT`, it also composes and
//! supervises one operator-selected discovery Cell. The Host owns deployment
//! replacement and PID0 generation lifetime.

use std::sync::Mutex;

use system::{system_capnp, Guest};
use wit_bindgen::StreamResult;

mod discovery;
mod policy;

#[allow(
    dead_code,
    clippy::extra_unused_type_parameters,
    clippy::match_single_binding
)]
mod registration_capnp {
    include!(concat!(env!("OUT_DIR"), "/registration_capnp.rs"));
}

mod kernel_runtime {
    wit_bindgen::generate!({
        path: "wit",
        world: "pid0",
        generate_all,
    });
}

use kernel_runtime::exports::wetware::kernel_runtime::boot::BootError;

type Membrane = system_capnp::membrane::Client;

const STATUS_COMPONENT_PATH: &str = "bin/status.wasm";
const STATUS_ROUTE: &str = "/status";

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("[kernel][{}] {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

static LOGGER: StderrLogger = StderrLogger;

fn init_logging() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

fn status_component_path(root: &str) -> Result<String, capnp::Error> {
    if root.is_empty() {
        return Err(capnp::Error::failed("WW_ROOT is empty".into()));
    }
    if root == "/" {
        Ok(format!("/{STATUS_COMPONENT_PATH}"))
    } else {
        Ok(format!(
            "{}/{}",
            root.trim_end_matches('/'),
            STATUS_COMPONENT_PATH
        ))
    }
}

struct StatusMembrane {
    peer_id: Vec<u8>,
    stat: system_capnp::stat::Client,
}

#[allow(refining_impl_trait)]
impl system_capnp::membrane::Server for StatusMembrane {
    fn graft(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::membrane::GraftParams,
        mut results: system_capnp::membrane::GraftResults,
    ) -> capnp::capability::Promise<(), capnp::Error> {
        let mut graft = results.get();
        graft.set_peer_id(&self.peer_id);
        graft.set_stat(self.stat.clone());
        capnp::capability::Promise::ok(())
    }
}

async fn install_status_route(
    peer_id: Vec<u8>,
    stat: system_capnp::stat::Client,
    listener: system_capnp::http_listener::Client,
    runtime: &system_capnp::runtime::Client,
) -> Result<(), capnp::Error> {
    let root = std::env::var("WW_ROOT")
        .map_err(|error| capnp::Error::failed(format!("WW_ROOT is not set: {error}")))?;
    let path = status_component_path(&root)?;
    let wasm = std::fs::read(&path).map_err(|error| {
        capnp::Error::failed(format!("failed to read status component '{path}': {error}"))
    })?;

    let mut load = runtime.load_request();
    load.get().init_executable().set_bytecode(&wasm);
    let load = load.send();
    let executor = load.pipeline.get_executor();

    let membrane: Membrane = capnp_rpc::new_client(StatusMembrane { peer_id, stat });
    let mut listen = listener.listen_request();
    listen.get().set_executor(executor);
    listen.get().set_prefix(STATUS_ROUTE);
    listen.get().set_membrane(membrane);
    let registration = listen.send();
    system::bytecode_executor(load.promise.await?.get()?)?;
    registration.promise.await?;

    log::info!("registered {STATUS_ROUTE} with {path}");
    Ok(())
}

async fn install_services(membrane: &Membrane) -> capnp::Result<Option<policy::Supervisor>> {
    let graft_response = membrane.graft_request().send().promise.await?;
    let graft = graft_response.get()?;
    if !graft.has_peer_id() {
        return Err(capnp::Error::failed(
            "Membrane.graft result is missing required peerId".into(),
        ));
    }
    let peer_id = graft.get_peer_id()?.to_vec();
    if peer_id.is_empty() {
        return Err(capnp::Error::failed(
            "Membrane.graft result contains an empty peerId".into(),
        ));
    }
    let http = graft.get_network()?.get_http();
    if http.has_listener() {
        let stat = graft.get_stat()?;
        let listener = http.get_listener()?;
        let runtime = graft.get_runtime()?;
        install_status_route(peer_id.clone(), stat, listener, &runtime).await?;
    }
    // Reserve the kernel's own services before delegating listeners.
    let policy = policy::activate(graft).await.map_err(|error| {
        capnp::Error::failed(format!("failed to activate /boot/auth.wasm: {error}"))
    })?;
    let discovery = discovery::activate(graft).await.map_err(|error| {
        capnp::Error::failed(format!("failed to activate /boot/discovery.wasm: {error}"))
    })?;
    Ok(combine_supervisors(policy, discovery))
}

fn combine_supervisors(
    policy: Option<policy::Supervisor>,
    discovery: Option<discovery::Supervisor>,
) -> Option<policy::Supervisor> {
    use futures::FutureExt;
    match (policy, discovery) {
        (None, None) => None,
        (Some(policy), None) => Some(policy),
        (None, Some(discovery)) => Some(discovery),
        (Some(policy), Some(discovery)) => Some(Box::pin(async move {
            futures::select_biased! {
                error = policy.fuse() => error,
                error = discovery.fuse() => error,
            }
        })),
    }
}

async fn wait_for_tty_exit() {
    if std::env::var("WW_TTY").is_err() {
        return std::future::pending().await;
    }
    let (mut stdin, _completion) = kernel_runtime::wasi::cli::stdin::read_via_stream();
    loop {
        let (status, bytes) = stdin.read(Vec::with_capacity(4096)).await;
        match status {
            StreamResult::Complete(_) if !bytes.is_empty() => {
                log::info!("terminal input received");
            }
            StreamResult::Complete(_) => continue,
            StreamResult::Dropped | StreamResult::Cancelled => return,
        }
    }
}

static SESSION: Mutex<Option<system::PreparedSession>> = Mutex::new(None);

struct Kernel;

impl kernel_runtime::exports::wetware::kernel_runtime::boot::Guest for Kernel {
    async fn initialize() -> Result<(), BootError> {
        init_logging();
        let session = system::prepare_session(move |membrane: Membrane| async move {
            let policy = install_services(&membrane).await?;
            Ok(async move {
                use futures::FutureExt;
                if let Some(supervisor) = policy {
                    futures::select_biased! {
                        error = supervisor.fuse() => {
                            log::error!("{error}");
                            return Err(error);
                        }
                        () = wait_for_tty_exit().fuse() => (),
                    }
                } else {
                    wait_for_tty_exit().await;
                }
                Ok(())
            })
        })
        .await
        .map_err(|error| BootError {
            code: 2,
            message: error.to_string(),
        })?;
        *SESSION.lock().unwrap() = Some(session);
        Ok(())
    }
}

kernel_runtime::export!(Kernel with_types_in kernel_runtime);

impl Guest for Kernel {
    async fn run() -> Result<(), ()> {
        log::info!("ready");
        let session = SESSION.lock().unwrap().take().ok_or(())?;
        session.run().await.map_err(|_| ())
    }
}

system::export!(Kernel);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_path_is_root_relative() {
        assert_eq!(
            status_component_path("/ipfs/example").expect("resolve status path"),
            "/ipfs/example/bin/status.wasm"
        );
    }

    #[test]
    fn combined_supervisors_return_either_failure_or_none() {
        assert!(combine_supervisors(None, None).is_none());
        let failure = || -> policy::Supervisor {
            Box::pin(futures::future::ready(capnp::Error::failed(
                "child failed".into(),
            )))
        };
        let discovery = combine_supervisors(None, Some(failure())).unwrap();
        assert!(futures::executor::block_on(discovery)
            .to_string()
            .contains("child failed"));
        let policy = combine_supervisors(Some(failure()), None).unwrap();
        assert!(futures::executor::block_on(policy)
            .to_string()
            .contains("child failed"));
        let combined = combine_supervisors(Some(failure()), Some(failure())).unwrap();
        assert!(futures::executor::block_on(combined)
            .to_string()
            .contains("child failed"));
    }
}
