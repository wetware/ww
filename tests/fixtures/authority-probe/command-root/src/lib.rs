//! Test PID0. Provision one image-bound executor to one Ed25519 recipient.
use capnp::traits::HasTypeId;
use system::{auth_capnp, system_capnp, Guest};

mod kernel_runtime {
    wit_bindgen::generate!({
        path: "../../../../std/kernel/wit",
        world: "pid0",
        generate_all,
    });
}

type Membrane = system_capnp::membrane::Client;

struct CommandGrant {
    peer: Vec<u8>,
    executor: system_capnp::executor::Client,
}

impl system_capnp::membrane::Server for CommandGrant {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: system_capnp::membrane::GraftParams,
        mut results: system_capnp::membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut graft = results.get();
        graft.set_peer_id(&self.peer);
        let mut extra = graft.init_extras(1).get(0);
        extra.set_name("command.executor");
        extra
            .init_cap()
            .set_as_capability(self.executor.client.clone().hook);
        Ok(())
    }
}

fn authorize(mut policy: auth_capnp::authority_policy::Builder<'_>, public_key: &[u8; 32]) {
    let mut profile = policy.reborrow().init_profiles(1).get(0);
    profile.set_name("command");
    // The terminal applies the profile to returned capabilities as well.
    let methods = [
        (Membrane::TYPE_ID, 0),                          // graft
        (system_capnp::executor::Client::TYPE_ID, 0),    // spawn
        (system_capnp::executor::Client::TYPE_ID, 1),    // bytecodeCid
        (system_capnp::process::Client::TYPE_ID, 0),     // stdin
        (system_capnp::process::Client::TYPE_ID, 1),     // stdout
        (system_capnp::process::Client::TYPE_ID, 2),     // stderr
        (system_capnp::process::Client::TYPE_ID, 3),     // wait
        (system_capnp::byte_stream::Client::TYPE_ID, 0), // read
        (system_capnp::byte_stream::Client::TYPE_ID, 1), // write
        (system_capnp::byte_stream::Client::TYPE_ID, 2), // close
    ];
    let mut allowed = profile.init_methods(methods.len() as u32);
    for (index, (interface, ordinal)) in methods.into_iter().enumerate() {
        let mut method = allowed.reborrow().get(index as u32);
        method.set_interface_id(interface);
        method.set_ordinal(ordinal);
    }
    let mut recipient = policy.init_recipients(1).get(0);
    recipient.set_verifying_key(public_key);
    recipient.set_profile("command");
}

async fn install(membrane: Membrane) -> capnp::Result<()> {
    let image = std::path::PathBuf::from(
        std::env::var("WW_ROOT").map_err(|e| capnp::Error::failed(format!("WW_ROOT: {e}")))?,
    );
    let bytes = std::fs::read(image.join("bin/program.wasm"))
        .map_err(|e| capnp::Error::failed(format!("read program.wasm: {e}")))?;
    let key: [u8; 32] = std::fs::read(image.join("etc/command-test.key"))
        .map_err(|e| capnp::Error::failed(format!("read command-test.key: {e}")))?
        .try_into()
        .map_err(|_| capnp::Error::failed("command-test.key must contain 32 bytes".into()))?;
    let response = membrane.graft_request().send().promise.await?;
    let graft = response.get()?;
    let mut load = graft.get_runtime()?.load_request();
    load.get().set_wasm(&bytes);
    let executor = load.send().promise.await?.get()?.get_executor()?;
    let grant: Membrane = capnp_rpc::new_client(CommandGrant {
        peer: graft.get_peer_id()?.to_vec(),
        executor,
    });
    let mut publish = graft
        .get_network()?
        .get_vat()
        .get_listener()?
        .serve_authenticated_request();
    publish.get().set_protocol("command-test");
    publish
        .get()
        .init_cap()
        .set_as_capability(grant.client.hook);
    authorize(publish.get().init_policy(), &key);
    publish.send().promise.await?;
    kernel_runtime::wetware::kernel_runtime::readiness::kernel_ready()
        .map_err(|e| capnp::Error::failed(format!("kernel readiness: {e:?}")))?;
    std::future::pending().await
}

struct Kernel;
impl Guest for Kernel {
    async fn run() -> Result<(), ()> {
        system::run(install)
            .await
            .map_err(|error| eprintln!("command-test PID0: {error}"))
    }
}

system::export!(Kernel);
