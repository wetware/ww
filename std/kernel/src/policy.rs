//! Stock PID0 owns the policy Process. Only its PolicyService crosses the
//! private registration boundary. The policy chooses each user's grants.
use std::{io::Read, path::Path};

use futures::future::{select, Either, LocalBoxFuture};
use sys::{membrane, process};
use system::{auth_capnp, http_capnp, routing_capnp, system_capnp as sys, ExtraError};

use crate::registration_capnp::{policy_service, registrar};

// Any completion, including exit status zero, is a policy failure.
pub(super) type Supervisor = LocalBoxFuture<'static, capnp::Error>;

// Copy distributable references explicitly. PID0 keeps the root Membrane,
// its extras (including auth.register), and the unattributed Runtime.
// peerId identifies the node. Identity would let the policy sign as it.
struct PolicyGrant {
    peer_id: Vec<u8>,
    command_path: Vec<Vec<u8>>,
    stat: sys::stat::Client,
    stream_listener: sys::stream_listener::Client,
    stream_dialer: sys::stream_dialer::Client,
    vat_listener: sys::vat_listener::Client,
    vat_dialer: sys::vat_client::Client,
    http_listener: Option<sys::http_listener::Client>,
    http_dialer: Option<http_capnp::http_client::Client>,
    finder: routing_capnp::finder::Client,
    announcer: routing_capnp::announcer::Client,
    authority: auth_capnp::authority::Client,
}

impl PolicyGrant {
    fn from_root(root: membrane::graft_results::Reader<'_>) -> capnp::Result<Self> {
        let network = root.get_network()?;
        let http = network.get_http();
        let routing = root.get_routing()?;
        Ok(Self {
            peer_id: root.get_peer_id()?.to_vec(),
            command_path: system::command_path(root)?,
            stat: root.get_stat()?,
            stream_listener: network.get_stream().get_listener()?,
            stream_dialer: network.get_stream().get_dialer()?,
            vat_listener: network.get_vat().get_listener()?,
            vat_dialer: network.get_vat().get_dialer()?,
            http_listener: http
                .has_listener()
                .then(|| http.get_listener())
                .transpose()?,
            http_dialer: http.has_dialer().then(|| http.get_dialer()).transpose()?,
            finder: routing.get_finder()?,
            announcer: routing.get_announcer()?,
            authority: root.get_authority()?,
        })
    }
}

impl membrane::Server for PolicyGrant {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        system::set_command_path(grant.reborrow(), &self.command_path)?;
        grant.set_stat(self.stat.clone());
        let mut network = grant.reborrow().init_network();
        let mut stream = network.reborrow().init_stream();
        stream.set_listener(self.stream_listener.clone());
        stream.set_dialer(self.stream_dialer.clone());
        let mut vat = network.reborrow().init_vat();
        vat.set_listener(self.vat_listener.clone());
        vat.set_dialer(self.vat_dialer.clone());
        let mut http = network.init_http();
        if let Some(listener) = &self.http_listener {
            http.set_listener(listener.clone());
        }
        if let Some(dialer) = &self.http_dialer {
            http.set_dialer(dialer.clone());
        }
        let mut routing = grant.reborrow().init_routing();
        routing.set_finder(self.finder.clone());
        routing.set_announcer(self.announcer.clone());
        grant.set_authority(self.authority.clone());
        Ok(())
    }
}

pub(super) async fn activate(
    root: membrane::graft_results::Reader<'_>,
) -> capnp::Result<Option<Supervisor>> {
    // The Host verified the exact sibling of kernel.wasm in this root.
    // Never use a failed filesystem read to infer absence.
    let registrar: registrar::Client = match system::get_extra(&root.get_extras()?, "auth.register")
    {
        Ok(registrar) => registrar,
        Err(ExtraError::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(capnp::Error::failed(error.to_string())),
    };
    let fhs = std::env::var("WW_ROOT")
        .map_err(|error| capnp::Error::failed(format!("WW_ROOT: {error}")))?;
    let file = std::fs::File::open(Path::new(&fhs).join("boot/auth.wasm"))?;
    // Match Runtime.load's component limit without buffering an oversized file.
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    let mut wasm = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut wasm)?;
    if wasm.len() > MAX_BYTES {
        return Err(capnp::Error::failed(
            "policy exceeds the 8 MiB component limit".into(),
        ));
    }
    let executor = system::load_bytecode(&root.get_runtime()?, &wasm).await?;
    let mut spawn = executor.spawn_request();
    spawn
        .get()
        .set_membrane(capnp_rpc::new_client(PolicyGrant::from_root(root)?));
    spawn.get().init_args(1).set(0, "auth");
    spawn
        .get()
        .init_env(1)
        .set(0, format!("WW_ROOT={fhs}").as_str());
    let child = spawn.send().promise.await?.get()?.get_process()?;

    let bootstrap = child.bootstrap_request().send().promise;
    let install = async move {
        let export: policy_service::Client =
            bootstrap.await?.get()?.get_cap().get_as_capability()?;
        let mut request = registrar.install_request();
        request.get().set_policy(export);
        // Every selected policy may distribute execution within Host limits.
        // Terminal supplies the offer only during verified authorization.
        request.get().init_execution().set_general(());
        request.send().promise.await?;
        capnp::Result::Ok(())
    };
    // Observe exit during the handshake and across initialize -> run with
    // the same owning Process and outstanding wait. Prefer exit on a tie.
    let supervisor: Supervisor = Box::pin(supervise(child));
    match select(supervisor, Box::pin(install)).await {
        Either::Left((error, _)) => Err(error),
        Either::Right((installed, supervisor)) => {
            installed?;
            Ok(Some(supervisor))
        }
    }
}

async fn supervise(child: process::Client) -> capnp::Error {
    // stdout is a bounded pipe. Drain it without treating guest output as
    // a readiness signal or forwarding it to the operator's terminal.
    let drain = async {
        let response = child.stdout_request().send().promise.await?;
        let stream = response.get()?.get_stream()?;
        loop {
            let mut read = stream.read_request();
            read.get().set_max_bytes(8192);
            if read.send().promise.await?.get()?.get_data()?.is_empty() {
                return capnp::Result::Ok(());
            }
        }
    };
    let wait = child.wait_request().send().promise;
    let response = match select(wait, Box::pin(drain)).await {
        Either::Left((response, _)) => response,
        Either::Right((_, wait)) => wait.await,
    };
    match response.and_then(|response| Ok(response.get()?.get_exit_code())) {
        Ok(code) => capnp::Error::failed(format!("policy exited unexpectedly with status {code}")),
        Err(_) => capnp::Error::failed("lost policy Process.wait".into()),
    }
}
