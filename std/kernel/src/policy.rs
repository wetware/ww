//! Stock PID0 owns the policy Process. Only its PolicyService crosses the
//! private registration boundary. The policy chooses each user's grants.
use std::{io::Read, path::Path};

use futures::future::{select, Either, LocalBoxFuture};
use sys::{membrane, process};
use system::{auth_capnp, http_capnp, routing_capnp, system_capnp as sys, ExtraError};

use crate::registration_capnp::{policy_service, registrar};

// Any completion, including exit status zero, is a policy failure.
pub(super) type Supervisor = LocalBoxFuture<'static, capnp::Error>;

// Copy distributable references explicitly. PID0 keeps the root Membrane and
// all root extras (including auth.register and discovery.*) and withholds
// them from the policy Cell. peerId identifies the node. Identity would let
// the policy sign as it.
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
    // Only the Host supplies PID0's environment. Forward the selection,
    // never the private profile path, launcher configuration or credentials.
    let native = std::env::var("WW_NATIVE_PROFILE").ok();
    let mut env = spawn.get().init_env(1 + u32::from(native.is_some()));
    env.set(0, format!("WW_ROOT={fhs}").as_str());
    if let Some(selection) = &native {
        env.set(1, format!("WW_NATIVE_PROFILE={selection}").as_str());
    }
    let child = spawn.send().promise.await?.get()?.get_process()?;

    let bootstrap = child.bootstrap_request().send().promise;
    let install = async move {
        let export: policy_service::Client =
            bootstrap.await?.get()?.get_cap().get_as_capability()?;
        let mut request = registrar.install_request();
        request.get().set_policy(export);
        // Every selected policy may distribute execution within Host limits.
        // Terminal supplies the issuer only during verified authorization.
        let mut execution = request.get().init_execution();
        let mut runtime = execution.reborrow().init_runtime();
        runtime.reborrow().init_wasm().set_any(());
        runtime.set_acquire_wasm(true);
        // Only a provisioned Host supplies this flag to PID0. Preserve any
        // exact prepared profile below when requesting acquisition as well.
        if std::env::var("WW_CONTAINER_PULL").as_deref() == Ok("1") {
            runtime.set_acquire_containers(true);
            runtime.init_containers().set_any(());
        }
        let mut direct = execution.reborrow().init_direct();
        direct.reborrow().init_wasm().set_any(());
        direct.set_acquire_wasm(true);
        if let Some(selection) = native {
            let invalid = || capnp::Error::failed("invalid native selection".into());
            let (route, cid) = selection.split_once(':').ok_or_else(invalid)?;
            let scope = match route {
                "runtime" => execution.get_runtime()?,
                "direct" | "once" => execution.get_direct()?,
                _ => return Err(invalid()),
            };
            let mut image = scope.init_containers().init_only(1).get(0);
            image.set_manifest(&hex::decode(cid).map_err(|_| invalid())?);
            image.set_platform("linux/arm64");
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::traits::{Imbue, ImbueMut};
    use system::discovery_capnp::{connectivity, interfaces};

    struct Stub;

    impl sys::stat::Server for Stub {}
    impl sys::stream_listener::Server for Stub {}
    impl sys::stream_dialer::Server for Stub {}
    impl sys::vat_listener::Server for Stub {}
    impl sys::vat_client::Server for Stub {}
    impl routing_capnp::finder::Server for Stub {}
    impl routing_capnp::announcer::Server for Stub {}
    impl auth_capnp::authority::Server for Stub {}
    impl interfaces::Server for Stub {}
    impl connectivity::Server for Stub {}

    #[test]
    fn policy_grant_withholds_root_discovery_extras() -> capnp::Result<()> {
        let mut message = capnp::message::Builder::new_default();
        let mut cap_table = Vec::new();
        {
            let mut root = message.init_root::<membrane::graft_results::Builder<'_>>();
            root.imbue_mut(&mut cap_table);
            root.set_peer_id(b"peer-id");
            root.set_stat(capnp_rpc::new_client(Stub));
            let mut network = root.reborrow().init_network();
            {
                let mut stream = network.reborrow().init_stream();
                stream.set_listener(capnp_rpc::new_client(Stub));
                stream.set_dialer(capnp_rpc::new_client(Stub));
            }
            {
                let mut vat = network.reborrow().init_vat();
                vat.set_listener(capnp_rpc::new_client(Stub));
                vat.set_dialer(capnp_rpc::new_client(Stub));
            }
            let mut routing = root.reborrow().init_routing();
            routing.set_finder(capnp_rpc::new_client(Stub));
            routing.set_announcer(capnp_rpc::new_client(Stub));
            root.set_authority(capnp_rpc::new_client(Stub));
            let mut extras = root.reborrow().init_extras(2);
            {
                let mut item = extras.reborrow().get(0);
                item.set_name("discovery.interfaces");
                let client: interfaces::Client = capnp_rpc::new_client(Stub);
                item.init_cap().set_as_capability(client.client.hook);
            }
            {
                let mut item = extras.reborrow().get(1);
                item.set_name("discovery.connectivity");
                let client: connectivity::Client = capnp_rpc::new_client(Stub);
                item.init_cap().set_as_capability(client.client.hook);
            }
        }
        let mut message = message.get_root_as_reader::<membrane::graft_results::Reader<'_>>()?;
        message.imbue(&cap_table);
        assert_eq!(message.get_extras()?.len(), 2);
        let policy: membrane::Client = capnp_rpc::new_client(PolicyGrant::from_root(message)?);
        let reply = futures::executor::block_on(policy.graft_request().send().promise)?;
        let grant = reply.get()?;
        assert_eq!(grant.get_peer_id()?, b"peer-id");
        assert_eq!(grant.get_extras()?.len(), 0);
        assert!(system::get_extra::<interfaces::Client>(
            &grant.get_extras()?,
            "discovery.interfaces"
        )
        .is_err());
        assert!(system::get_extra::<connectivity::Client>(
            &grant.get_extras()?,
            "discovery.connectivity"
        )
        .is_err());
        assert!(!grant.has_identity());
        Ok(())
    }
}
