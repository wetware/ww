//! Test PID0 owns the policy Process and registers its bootstrap before readiness.

use std::{fs, path::PathBuf, sync::Mutex};

use capnp::capability::Rc;
use system::system_capnp::{membrane, process, stat};

use crate::{
    failed,
    fixture_capnp::{barrier, service},
    registration_capnp::{policy_service, registrar},
    Probe,
};

mod kernel_runtime {
    wit_bindgen::generate!({
        path: "../../../std/kernel/wit",
        world: "pid0",
        generate_all,
    });
}

use kernel_runtime::exports::wetware::kernel_runtime::boot::{BootError, Guest};

struct PolicyGrant {
    peer_id: Vec<u8>,
    stat: stat::Client,
    service: service::Client,
    barrier: Option<barrier::Client>,
}

impl membrane::Server for PolicyGrant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        grant.set_stat(self.stat.clone());
        let mut extras = grant.init_extras(1 + u32::from(self.barrier.is_some()));
        let mut service = extras.reborrow().get(0);
        service.set_name("service");
        service
            .init_cap()
            .set_as_capability(self.service.client.clone().hook);
        if let Some(barrier) = &self.barrier {
            let mut export = extras.get(1);
            export.set_name("barrier");
            export
                .init_cap()
                .set_as_capability(barrier.client.clone().hook);
        }
        Ok(())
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
    let mut remaining = b"ready\n".as_slice();
    while !remaining.is_empty() {
        let mut read = stream.read_request();
        read.get().set_max_bytes(remaining.len() as u32);
        let response = read.send().promise.await?;
        let bytes = response.get()?.get_data()?;
        if bytes.is_empty() {
            return Err(failed("policy exited before readiness"));
        }
        remaining = remaining
            .strip_prefix(bytes)
            .ok_or_else(|| failed("invalid policy readiness signal"))?;
    }
    Ok(())
}

async fn install(root: membrane::Client) -> capnp::Result<Option<process::Client>> {
    let path = PathBuf::from(std::env::var("WW_ROOT").map_err(failed)?);
    let users = fs::read_to_string(path.join("etc/users"))?;
    let setting = fs::read_to_string(path.join("etc/mode"))?;
    let mut fields = setting.split_whitespace();
    let mode = fields.next().ok_or_else(|| failed("missing mode"))?;
    let image = if mode == "images" {
        let cid = fields.next().ok_or_else(|| failed("missing command CID"))?;
        let bytes = fields
            .next()
            .ok_or_else(|| failed("missing command bytes"))?;
        Some((cid, bytes))
    } else {
        None
    };
    let response = root.graft_request().send().promise.await?;
    let grant = response.get()?;
    let extras = grant.get_extras()?;
    if mode == "absent" {
        if !extras.is_empty() {
            return Err(failed("unexpected root export without /boot/auth.wasm"));
        }
        return Ok(None);
    }
    let registrar: registrar::Client = system::get_extra(&extras, "auth.register")?;
    if mode == "invalid" {
        // A non-null capability cast to PolicyService is insufficient.
        let mut request = registrar.install_request();
        request.get().set_policy(policy_service::Client {
            client: grant.get_stat()?.client,
        });
        if request.send().promise.await.is_ok() {
            return Err(failed("Host accepted Stat as a policy"));
        }
        return Ok(None);
    }
    if mode == "missing" {
        // Return success from initialize without installing a policy. The
        // Host must independently refuse to publish readiness.
        return Ok(None);
    }
    let barrier = if mode == "pending" {
        Some(system::get_extra(&extras, "barrier")?)
    } else {
        None
    };
    let executor = system::load_bytecode(
        &grant.get_runtime()?,
        &fs::read(path.join("boot/auth.wasm"))?,
    )
    .await?;
    let mut spawn = executor.spawn_request();
    spawn.get().set_membrane(capnp_rpc::new_client(PolicyGrant {
        peer_id: grant.get_peer_id()?.to_vec(),
        stat: grant.get_stat()?,
        service: crate::shared::service(),
        barrier,
    }));
    let mut args = spawn.get().init_args(3 + u32::from(image.is_some()));
    args.set(0, "policy");
    args.set(1, users.as_str());
    // Keep the policy decision identical across the two general boots.
    args.set(2, if mode == "limited" { "general" } else { mode });
    if let Some((_, bytes)) = image {
        args.set(3, bytes);
    }
    let child = spawn.send().promise.await?.get()?.get_process()?;
    wait_ready(&child).await?;
    let bootstrap = child.bootstrap_request().send().promise.await?;
    let policy: policy_service::Client = bootstrap.get()?.get_cap().get_as_capability()?;
    let mut install = registrar.install_request();
    install.get().set_policy(policy.clone());
    if matches!(mode, "general" | "limited" | "shared") {
        let mut ceiling = install.get().init_execution();
        ceiling.reborrow().init_runtime().init_wasm().set_any(());
        ceiling.reborrow().init_direct().init_wasm().set_any(());
        if mode == "limited" {
            ceiling
                .init_limits()
                .init_wasm()
                .init_lifetime()
                .set_restrict_to(1);
        }
    } else if let Some((cid, _)) = image {
        install
            .get()
            .init_execution()
            .init_direct()
            .init_wasm()
            .init_only(1)
            .set(0, &hex::decode(cid).map_err(failed)?);
    }
    install.send().promise.await?;

    let mut duplicate = registrar.install_request();
    duplicate.get().set_policy(policy);
    match duplicate.send().promise.await {
        Err(error) if error.to_string().contains("duplicate registration") => Ok(Some(child)),
        Err(error) => Err(error),
        Ok(_) => Err(failed("duplicate policy registration succeeded")),
    }
}

static SESSION: Mutex<Option<system::PreparedSession>> = Mutex::new(None);

impl Guest for Probe {
    async fn initialize() -> Result<(), BootError> {
        let session = system::prepare_session(|root| async move {
            let child = install(root).await?;
            Ok(async move {
                let Some(child) = child else {
                    return std::future::pending().await;
                };
                let response = child.wait_request().send().promise.await?;
                Err(failed(format!(
                    "policy exited unexpectedly with status {}",
                    response.get()?.get_exit_code()
                )))
            })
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

pub(super) async fn run() -> capnp::Result<()> {
    let session = SESSION
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| failed("missing PID0 session"))?;
    session.run().await
}

kernel_runtime::export!(Probe with_types_in kernel_runtime);
