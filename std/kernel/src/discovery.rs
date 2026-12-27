//! Stock PID0 composition for one operator-selected discovery Cell.
//!
//! The Host supplies `Interfaces` and `Connectivity` through the root
//! Membrane extras. PID0 forwards those capabilities directly through the
//! discovery Cell's bootstrap Membrane extras and grants no other authority.
//! Absence of `/boot/discovery.wasm` disables discovery.

use std::{
    fs::File,
    io::{self, Read},
    net::SocketAddrV4,
    path::{Path, PathBuf},
};

use futures::future::{select, Either, LocalBoxFuture};
use system::{
    discovery_capnp::{connectivity, interfaces},
    system_capnp as sys,
};

const DISCOVERY_COMPONENT_PATH: &str = "boot/discovery.wasm";
const MAX_BYTES: usize = 8 * 1024 * 1024;

// Any completion, including exit status zero, is a discovery failure.
pub(super) type Supervisor = LocalBoxFuture<'static, capnp::Error>;

struct DiscoveryGrant {
    peer_id: Vec<u8>,
    interfaces: interfaces::Client,
    connectivity: connectivity::Client,
}

impl sys::membrane::Server for DiscoveryGrant {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: sys::membrane::GraftParams,
        mut results: sys::membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        let mut extras = grant.init_extras(2);
        {
            let mut item = extras.reborrow().get(0);
            item.set_name("discovery.interfaces");
            item.init_cap()
                .set_as_capability(self.interfaces.client.clone().hook);
        }
        {
            let mut item = extras.reborrow().get(1);
            item.set_name("discovery.connectivity");
            item.init_cap()
                .set_as_capability(self.connectivity.client.clone().hook);
        }
        Ok(())
    }
}

fn discovery_component_path(root: &str) -> Result<PathBuf, capnp::Error> {
    if root.is_empty() {
        return Err(capnp::Error::failed("WW_ROOT is empty".into()));
    }
    Ok(Path::new(root).join(DISCOVERY_COMPONENT_PATH))
}

fn component_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn component_exists(fhs: &str) -> capnp::Result<bool> {
    let path = discovery_component_path(fhs)?;
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if component_absent(&error) => {
            // CidTree virtual paths resolve through open_at, while path
            // metadata is delegated to the staging directory and may report
            // NotFound before the virtual entry is materialized. Fall back to
            // open_at without reading.
            match File::open(&path) {
                Ok(_) => Ok(true),
                Err(error) if component_absent(&error) => Ok(false),
                Err(error) => Err(error.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

fn load_component(fhs: &str) -> capnp::Result<Option<Vec<u8>>> {
    let path = discovery_component_path(fhs)?;
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut wasm = Vec::new();
    file.by_ref()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut wasm)?;
    if wasm.len() > MAX_BYTES {
        return Err(capnp::Error::failed(
            "discovery Cell exceeds the 8 MiB component limit".into(),
        ));
    }
    Ok(Some(wasm))
}

fn resolve_discovery_endpoint(value: Option<&str>) -> capnp::Result<Option<SocketAddrV4>> {
    let value = value.unwrap_or(system::discovery_types::DEFAULT_DISCOVERY_ENDPOINT);
    match system::discovery_types::parse_discovery_endpoint(value) {
        Some(system::discovery_types::DiscoveryEndpoint::Multicast(endpoint)) => Ok(Some(endpoint)),
        Some(system::discovery_types::DiscoveryEndpoint::Disabled) => Ok(None),
        None => Err(capnp::Error::failed(format!(
            "invalid WW_DISCOVER endpoint: {value:?}"
        ))),
    }
}

pub(super) async fn activate(
    root: sys::membrane::graft_results::Reader<'_>,
) -> capnp::Result<Option<Supervisor>> {
    let fhs = match std::env::var("WW_ROOT") {
        Ok(fhs) if !fhs.is_empty() => fhs,
        // Without an FHS root there is no operator-selected component.
        _ => return Ok(None),
    };
    let discover = match std::env::var("WW_DISCOVER") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            if !component_exists(&fhs)? {
                return Ok(None);
            }
            return Err(capnp::Error::failed(
                "WW_DISCOVER is not valid UTF-8".into(),
            ));
        }
    };
    activate_with(root, &fhs, discover.as_deref()).await
}

async fn activate_with(
    root: sys::membrane::graft_results::Reader<'_>,
    fhs: &str,
    discover: Option<&str>,
) -> capnp::Result<Option<Supervisor>> {
    // Explicit opt-out disables launch before the component or its metadata
    // is opened or validated, so unreadable, directory or oversized files
    // cannot defeat it.
    if discover.is_some_and(|value| {
        matches!(
            system::discovery_types::parse_discovery_endpoint(value),
            Some(system::discovery_types::DiscoveryEndpoint::Disabled)
        )
    }) {
        return Ok(None);
    }
    // Absence of the operator-selected component disables discovery before
    // endpoint configuration or root authority is required.
    if !component_exists(fhs)? {
        return Ok(None);
    }
    let Some(endpoint) = resolve_discovery_endpoint(discover)? else {
        return Ok(None);
    };
    let Some(wasm) = load_component(fhs)? else {
        return Ok(None);
    };
    let peer_id = root.get_peer_id()?.to_vec();
    if peer_id.is_empty() {
        return Err(capnp::Error::failed(
            "Membrane.graft result contains an empty peerId".into(),
        ));
    }
    let extras = root.get_extras()?;
    let grant = DiscoveryGrant {
        peer_id,
        interfaces: system::get_extra(&extras, "discovery.interfaces")?,
        connectivity: system::get_extra(&extras, "discovery.connectivity")?,
    };
    let executor = system::load_bytecode(&root.get_runtime()?, &wasm).await?;
    let mut spawn = executor.spawn_request();
    spawn.get().set_membrane(capnp_rpc::new_client(grant));
    spawn.get().init_args(1).set(0, "discovery");
    let mut env = spawn.get().init_env(2);
    let fhs_env = format!("WW_ROOT={fhs}");
    env.set(0, fhs_env.as_str());
    let discover_env = format!("WW_DISCOVER={endpoint}");
    env.set(1, discover_env.as_str());
    let child = spawn.send().promise.await?.get()?.get_process()?;
    Ok(Some(Box::pin(supervise(child))))
}

async fn supervise(child: sys::process::Client) -> capnp::Error {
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
        Ok(code) => capnp::Error::failed(format!(
            "discovery Cell exited unexpectedly with status {code}"
        )),
        Err(_) => capnp::Error::failed("lost discovery Cell Process.wait".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        rc::Rc,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Stub;

    impl interfaces::Server for Stub {}
    impl connectivity::Server for Stub {}

    fn temp_root(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ww-discovery-pid0-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    struct StubRuntime {
        wasm: Vec<u8>,
        executor: sys::executor::Client,
    }

    #[allow(refining_impl_trait)]
    impl sys::runtime::Server for StubRuntime {
        async fn load(
            self: Rc<Self>,
            params: sys::runtime::LoadParams,
            mut results: sys::runtime::LoadResults,
        ) -> capnp::Result<()> {
            let executable = params.get()?.get_executable()?;
            let bytes = match executable.which()? {
                system::system_capnp::executable::Bytecode(bytes) => bytes?,
                _ => return Err(capnp::Error::failed("expected bytecode executable".into())),
            };
            assert_eq!(bytes, self.wasm.as_slice());
            let mut out = results.get();
            {
                let mut loaded = out.reborrow().init_outcome().init_loaded();
                let mut cid = [0u8; 36];
                cid[..4].copy_from_slice(&[1, 0x55, 0x1e, 32]);
                loaded.reborrow().init_bytecode_cid().set_bytes(&cid);
            }
            out.set_executor(self.executor.clone());
            Ok(())
        }
    }

    #[derive(Default)]
    struct Observed {
        args: Vec<String>,
        env: Vec<String>,
        membrane: Option<sys::membrane::Client>,
    }

    struct StubExecutor {
        observed: Rc<RefCell<Observed>>,
    }

    #[allow(refining_impl_trait)]
    impl sys::executor::Server for StubExecutor {
        async fn spawn(
            self: Rc<Self>,
            params: sys::executor::SpawnParams,
            mut results: sys::executor::SpawnResults,
        ) -> capnp::Result<()> {
            let params = params.get()?;
            let mut args = Vec::new();
            for arg in params.get_args()?.iter() {
                args.push(arg?.to_str()?.to_string());
            }
            let mut env = Vec::new();
            for item in params.get_env()?.iter() {
                env.push(item?.to_str()?.to_string());
            }
            {
                let mut observed = self.observed.borrow_mut();
                observed.args = args;
                observed.env = env;
                observed.membrane = Some(params.get_membrane()?);
            }
            results
                .get()
                .set_process(capnp_rpc::new_client(StubProcess));
            Ok(())
        }
    }

    struct StubProcess;

    #[allow(refining_impl_trait)]
    impl sys::process::Server for StubProcess {
        async fn wait(
            self: Rc<Self>,
            _: sys::process::WaitParams,
            mut results: sys::process::WaitResults,
        ) -> capnp::Result<()> {
            results.get().set_exit_code(42);
            Ok(())
        }
    }

    struct Root {
        runtime: Option<sys::runtime::Client>,
        interfaces: interfaces::Client,
        connectivity: connectivity::Client,
        extras: bool,
    }

    #[allow(refining_impl_trait)]
    impl sys::membrane::Server for Root {
        async fn graft(
            self: Rc<Self>,
            _: sys::membrane::GraftParams,
            mut results: sys::membrane::GraftResults,
        ) -> capnp::Result<()> {
            let mut grant = results.get();
            grant.set_peer_id(b"peer-id");
            if let Some(runtime) = &self.runtime {
                grant.set_runtime(runtime.clone());
            }
            if self.extras {
                let mut extras = grant.reborrow().init_extras(2);
                {
                    let mut item = extras.reborrow().get(0);
                    item.set_name("discovery.interfaces");
                    item.init_cap()
                        .set_as_capability(self.interfaces.client.clone().hook);
                }
                {
                    let mut item = extras.reborrow().get(1);
                    item.set_name("discovery.connectivity");
                    item.init_cap()
                        .set_as_capability(self.connectivity.client.clone().hook);
                }
            }
            Ok(())
        }
    }

    #[test]
    fn discovery_absence_disables_without_requiring_authority() -> capnp::Result<()> {
        let root_dir = temp_root("absent");
        let root: sys::membrane::Client = capnp_rpc::new_client(Root {
            runtime: None,
            interfaces: capnp_rpc::new_client(Stub),
            connectivity: capnp_rpc::new_client(Stub),
            extras: false,
        });
        let reply = futures::executor::block_on(root.graft_request().send().promise)?;
        let grant = reply.get()?;
        let result =
            futures::executor::block_on(activate_with(grant, root_dir.to_str().unwrap(), None))?;
        assert!(result.is_none());
        std::fs::remove_dir_all(root_dir).unwrap();
        Ok(())
    }

    #[test]
    fn discovery_activation_spawns_with_narrow_membrane_and_env() -> capnp::Result<()> {
        let root_dir = temp_root("root");
        let boot = root_dir.join("boot");
        std::fs::create_dir_all(&boot).unwrap();
        let wasm = b"fake-discovery-cell".to_vec();
        std::fs::write(boot.join("discovery.wasm"), &wasm).unwrap();
        let observed = Rc::new(RefCell::new(Observed::default()));
        let executor: sys::executor::Client = capnp_rpc::new_client(StubExecutor {
            observed: observed.clone(),
        });
        let runtime: sys::runtime::Client = capnp_rpc::new_client(StubRuntime {
            wasm: wasm.clone(),
            executor,
        });
        let root: sys::membrane::Client = capnp_rpc::new_client(Root {
            runtime: Some(runtime),
            interfaces: capnp_rpc::new_client(Stub),
            connectivity: capnp_rpc::new_client(Stub),
            extras: true,
        });
        let reply = futures::executor::block_on(root.graft_request().send().promise)?;
        let grant = reply.get()?;
        let supervisor = futures::executor::block_on(activate_with(
            grant,
            root_dir.to_str().unwrap(),
            Some("239.1.2.3:1234"),
        ))?
        .expect("discovery component spawned");
        {
            let observed = observed.borrow();
            assert_eq!(observed.args, ["discovery"]);
            assert_eq!(
                observed.env,
                [
                    format!("WW_ROOT={}", root_dir.display()),
                    "WW_DISCOVER=239.1.2.3:1234".to_string(),
                ]
            );
            let membrane = observed.membrane.clone().unwrap();
            let response = futures::executor::block_on(membrane.graft_request().send().promise)?;
            let child = response.get()?;
            assert_eq!(child.get_peer_id()?, b"peer-id");
            assert!(!child.has_stat());
            assert!(!child.has_network());
            assert!(!child.has_routing());
            assert!(!child.has_runtime());
            assert!(!child.has_authority());
            assert!(!child.has_identity());
            let extras = child.get_extras()?;
            assert_eq!(extras.len(), 2);
            assert_eq!(extras.get(0).get_name()?, "discovery.interfaces");
            assert_eq!(extras.get(1).get_name()?, "discovery.connectivity");
            let _: interfaces::Client = system::get_extra(&extras, "discovery.interfaces")?;
            let _: connectivity::Client = system::get_extra(&extras, "discovery.connectivity")?;
        }
        let error = futures::executor::block_on(supervisor);
        assert!(error.to_string().contains("status 42"), "{error}");
        std::fs::remove_dir_all(root_dir).unwrap();
        Ok(())
    }

    #[test]
    fn discovery_endpoint_resolution_defaults_overrides_and_opts_out() -> capnp::Result<()> {
        assert_eq!(
            resolve_discovery_endpoint(None)?,
            Some("228.8.8.8:8822".parse().unwrap())
        );
        assert_eq!(
            resolve_discovery_endpoint(Some("239.1.2.3:1234"))?,
            Some("239.1.2.3:1234".parse().unwrap())
        );
        assert_eq!(resolve_discovery_endpoint(Some(" off "))?, None);
        assert_eq!(resolve_discovery_endpoint(Some("OFF"))?, None);
        for invalid in ["", "192.0.2.1:8822", "228.8.8.8:0", "bad"] {
            assert!(
                resolve_discovery_endpoint(Some(invalid)).is_err(),
                "{invalid:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn discovery_absent_component_ignores_invalid_endpoint_without_authority() -> capnp::Result<()>
    {
        let root_dir = temp_root("absent-invalid");
        let root: sys::membrane::Client = capnp_rpc::new_client(Root {
            runtime: None,
            interfaces: capnp_rpc::new_client(Stub),
            connectivity: capnp_rpc::new_client(Stub),
            extras: false,
        });
        let reply = futures::executor::block_on(root.graft_request().send().promise)?;
        let grant = reply.get()?;
        let result = futures::executor::block_on(activate_with(
            grant,
            root_dir.to_str().unwrap(),
            Some("invalid-endpoint"),
        ))?;
        assert!(result.is_none());
        std::fs::remove_dir_all(root_dir).unwrap();
        Ok(())
    }

    #[test]
    fn discovery_opt_out_disables_existing_component_without_authority() -> capnp::Result<()> {
        let root_dir = temp_root("opt-out");
        let boot = root_dir.join("boot");
        std::fs::create_dir_all(&boot).unwrap();
        std::fs::write(boot.join("discovery.wasm"), b"fake-discovery-cell").unwrap();
        let root: sys::membrane::Client = capnp_rpc::new_client(Root {
            runtime: None,
            interfaces: capnp_rpc::new_client(Stub),
            connectivity: capnp_rpc::new_client(Stub),
            extras: false,
        });
        let reply = futures::executor::block_on(root.graft_request().send().promise)?;
        let grant = reply.get()?;
        let result = futures::executor::block_on(activate_with(
            grant,
            root_dir.to_str().unwrap(),
            Some(" off "),
        ))?;
        assert!(result.is_none());
        std::fs::remove_dir_all(root_dir).unwrap();
        Ok(())
    }

    #[test]
    fn discovery_invalid_endpoint_or_missing_extras_fail_closed() -> capnp::Result<()> {
        let root_dir = temp_root("fail-closed");
        let boot = root_dir.join("boot");
        std::fs::create_dir_all(&boot).unwrap();
        std::fs::write(boot.join("discovery.wasm"), b"fake-discovery-cell").unwrap();
        let root: sys::membrane::Client = capnp_rpc::new_client(Root {
            runtime: None,
            interfaces: capnp_rpc::new_client(Stub),
            connectivity: capnp_rpc::new_client(Stub),
            extras: false,
        });
        let reply = futures::executor::block_on(root.graft_request().send().promise)?;
        let grant = reply.get()?;
        assert!(futures::executor::block_on(activate_with(
            grant,
            root_dir.to_str().unwrap(),
            Some("192.0.2.1:8822"),
        ))
        .is_err());
        let error = match futures::executor::block_on(activate_with(
            grant,
            root_dir.to_str().unwrap(),
            None,
        )) {
            Err(error) => error,
            Ok(_) => panic!("missing extras must fail closed"),
        };
        assert!(
            error.to_string().contains("discovery.interfaces"),
            "{error}"
        );
        std::fs::remove_dir_all(root_dir).unwrap();
        Ok(())
    }

    #[test]
    fn discovery_opt_out_precedes_invalid_component_errors() -> capnp::Result<()> {
        for kind in ["directory", "oversized"] {
            let root_dir = temp_root(&format!("opt-out-{kind}"));
            let boot = root_dir.join("boot");
            std::fs::create_dir_all(&boot).unwrap();
            let component = boot.join("discovery.wasm");
            if kind == "directory" {
                std::fs::create_dir(&component).unwrap();
            } else {
                let file = std::fs::File::create(&component).unwrap();
                file.set_len(MAX_BYTES as u64 + 1).unwrap();
            }
            let root: sys::membrane::Client = capnp_rpc::new_client(Root {
                runtime: None,
                interfaces: capnp_rpc::new_client(Stub),
                connectivity: capnp_rpc::new_client(Stub),
                extras: false,
            });
            let reply = futures::executor::block_on(root.graft_request().send().promise)?;
            let grant = reply.get()?;
            let disabled = futures::executor::block_on(activate_with(
                grant,
                root_dir.to_str().unwrap(),
                Some("off"),
            ))?;
            assert!(disabled.is_none(), "{kind} defeated opt-out");
            assert!(futures::executor::block_on(activate_with(
                grant,
                root_dir.to_str().unwrap(),
                None,
            ))
            .is_err());
            std::fs::remove_dir_all(root_dir).unwrap();
        }
        Ok(())
    }

    #[test]
    fn discovery_path_is_root_relative() {
        assert_eq!(
            discovery_component_path("/ipfs/example").unwrap(),
            Path::new("/ipfs/example/boot/discovery.wasm")
        );
        assert_eq!(
            discovery_component_path("/").unwrap(),
            Path::new("/boot/discovery.wasm")
        );
        assert!(discovery_component_path("").is_err());
    }

    #[test]
    fn discovery_grant_exposes_only_peer_metadata_and_discovery_extras() -> capnp::Result<()> {
        let interfaces: interfaces::Client = capnp_rpc::new_client(Stub);
        let connectivity: connectivity::Client = capnp_rpc::new_client(Stub);
        let grant = DiscoveryGrant {
            peer_id: b"peer-id".to_vec(),
            interfaces: interfaces.clone(),
            connectivity: connectivity.clone(),
        };
        let client: sys::membrane::Client = capnp_rpc::new_client(grant);
        let reply = futures::executor::block_on(client.graft_request().send().promise)?;
        let graft = reply.get()?;
        assert_eq!(graft.get_peer_id()?, b"peer-id");
        assert!(!graft.has_stat());
        assert!(!graft.has_network());
        assert!(!graft.has_routing());
        assert!(!graft.has_runtime());
        assert!(!graft.has_authority());
        assert!(!graft.has_identity());
        let extras = graft.get_extras()?;
        assert_eq!(extras.len(), 2);
        assert_eq!(extras.get(0).get_name()?, "discovery.interfaces");
        assert_eq!(extras.get(1).get_name()?, "discovery.connectivity");
        let _: interfaces::Client = system::get_extra(&extras, "discovery.interfaces")?;
        let _: connectivity::Client = system::get_extra(&extras, "discovery.connectivity")?;
        Ok(())
    }
}
