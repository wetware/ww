//! Test-only PID0. Load the fixture images and grant each child its own Membrane.

use std::{cell::Cell, io::Write, path::Path, sync::Mutex};

use capnp::capability::Rc;
use serde::Deserialize;
use system::auth_capnp::signer;
use system::system_capnp::{executor, membrane, process, runtime, vat_client, vat_listener};

use super::{failed, Membrane, Probe, LOGIN_SIGNER, WORKER};
use crate::{
    job_result::{JobResult, JOB_TOKEN},
    result_capnp::result_sink,
    RESULT_SINK,
};

mod kernel_runtime {
    wit_bindgen::generate!({
        path: "../../../std/kernel/wit",
        world: "pid0",
        generate_all,
    });
}

use kernel_runtime::exports::wetware::kernel_runtime::boot::{BootError, Guest};

#[derive(Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
enum Config {
    Publish {
        recipient: String,
        spawn_recipient: Option<String>,
        #[serde(default)]
        lifetime_io: bool,
    },
    Supervisor {
        provisioned: PackageLaunch,
        substituted: PackageLaunch,
        bytecode_cid: String,
        delegation_worker_cid: Option<String>,
    },
    Login {
        peer: String,
        expected_cid: String,
        expected_status: String,
        job_prefix: Option<String>,
    },
}

#[derive(Deserialize, PartialEq, Eq)]
struct PackageLaunch {
    recipient: String,
    root: String,
    entry: String,
}

struct SupervisorGrant {
    peer_id: Vec<u8>,
    runtime: Option<runtime::Client>,
    sink: Option<result_sink::Client>,
}

impl membrane::Server for SupervisorGrant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        if let Some(runtime) = &self.runtime {
            grant.set_runtime(runtime.clone());
        }
        if let Some(sink) = &self.sink {
            let mut export = grant.init_extras(1).get(0);
            export.set_name(RESULT_SINK);
            export
                .init_cap()
                .set_as_capability(sink.client.clone().hook);
        }
        Ok(())
    }
}

async fn launch_supervisor(
    root_membrane: &Membrane,
    provisioned: &PackageLaunch,
    requested: &PackageLaunch,
    bytecode_cid: &str,
    grant_runtime: bool,
    delegation: Option<(&str, result_sink::Client)>,
) -> capnp::Result<Option<process::Client>> {
    // Fixture config supplies the recipient assertion and canonical root.
    if provisioned != requested {
        return Ok(None);
    }
    let graft = root_membrane.graft_request().send().promise.await?;
    let graft = graft.get()?;
    let runtime = graft.get_runtime()?;
    let entry = format!("/ipfs/{}/{}", provisioned.root, provisioned.entry);
    let main = load(&runtime, Path::new(&entry)).await?;
    let identity = main.bytecode_cid_request().send().promise.await?;
    if identity.get()?.get_cid()?.to_str()? != bytecode_cid {
        return Err(failed("supervisor bytecode CID mismatch"));
    }

    let mut spawn = main.spawn_request();
    let mut params = spawn.get();
    let (worker_cid, sink) = match delegation {
        Some((cid, sink)) => (Some(cid), Some(sink)),
        None => (None, None),
    };
    params.set_membrane(capnp_rpc::new_client(SupervisorGrant {
        peer_id: graft.get_peer_id()?.to_vec(),
        runtime: grant_runtime.then_some(runtime),
        sink,
    }));
    let mut args = params.init_args(3 + u32::from(worker_cid.is_some()));
    args.set(0, provisioned.entry.as_str());
    args.set(2, provisioned.root.as_str());
    if let Some(cid) = worker_cid {
        args.set(1, "delegate");
        args.set(3, cid);
    } else {
        args.set(1, "supervise");
    }
    Ok(Some(spawn.send().promise.await?.get()?.get_process()?))
}

struct ChildGrant {
    peer_id: Vec<u8>,
    vat: VatGrant,
}

enum VatGrant {
    Publish(vat_listener::Client, executor::Client),
    Login(vat_client::Client, signer::Client),
}

impl membrane::Server for ChildGrant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        let network = grant.reborrow().init_network();
        let mut vat = network.get_vat();
        let (name, cap) = match &self.vat {
            VatGrant::Publish(listener, worker) => {
                vat.set_listener(listener.clone());
                (WORKER, worker.client.clone())
            }
            VatGrant::Login(dialer, signer) => {
                vat.set_dialer(dialer.clone());
                (LOGIN_SIGNER, signer.client.clone())
            }
        };
        let mut extra = grant.init_extras(1).get(0);
        extra.set_name(name);
        extra.init_cap().set_as_capability(cap.hook);
        Ok(())
    }
}

async fn load(runtime: &runtime::Client, path: &Path) -> capnp::Result<executor::Client> {
    let bytes =
        std::fs::read(path).map_err(|error| failed(format!("{}: {error}", path.display())))?;
    let mut load = runtime.load_request();
    load.get().set_wasm(&bytes);
    load.send().promise.await?.get()?.get_executor()
}

async fn spawn_probe(
    membrane: Membrane,
    root: &Path,
    config: Config,
) -> capnp::Result<(process::Client, bool)> {
    let response = membrane.graft_request().send().promise.await?;
    let grant = response.get()?;
    let runtime = grant.get_runtime()?;
    let probe = load(&runtime, &root.join("bin/probe.wasm")).await?;
    let vat = grant.get_network()?.get_vat();
    let (vat, args, publisher) = match config {
        Config::Publish {
            recipient,
            spawn_recipient,
            lifetime_io,
        } => {
            let mut args = vec!["publish".to_owned(), recipient];
            args.extend(spawn_recipient);
            if lifetime_io {
                args.push("lifetime-io".into());
            }
            (
                VatGrant::Publish(
                    vat.get_listener()?,
                    load(&runtime, &root.join("bin/worker.wasm")).await?,
                ),
                args,
                true,
            )
        }
        Config::Login {
            peer,
            expected_cid,
            expected_status,
            job_prefix,
        } => {
            let identity = grant.get_identity()?;
            let mut request = identity.signer_request();
            request
                .get()
                .set_domain(auth::SigningDomain::terminal_membrane().as_str());
            let signer = request.send().promise.await?.get()?.get_signer()?;
            let mut args = vec!["login".to_owned(), peer, expected_cid, expected_status];
            args.extend(job_prefix);
            (VatGrant::Login(vat.get_dialer()?, signer), args, false)
        }
        Config::Supervisor { .. } => return Err(failed("unexpected supervisor config")),
    };
    let child: Membrane = capnp_rpc::new_client(ChildGrant {
        peer_id: grant.get_peer_id()?.to_vec(),
        vat,
    });
    let mut spawn = probe.spawn_request();
    spawn.get().set_membrane(child);
    let mut argv = spawn.get().init_args(1 + args.len() as u32);
    argv.set(0, "remote-executor-probe");
    for (index, arg) in args.iter().enumerate() {
        argv.set(1 + index as u32, arg.as_str());
    }
    let process = spawn.send().promise.await?.get()?.get_process()?;
    Ok((process, publisher))
}

// Each probe emits one line. The publisher leaves stdout open after registration.
async fn read_report(child: &process::Client) -> capnp::Result<String> {
    let stream = child
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut output = Vec::new();
    while output.len() < 4096 {
        let mut read = stream.read_request();
        read.get().set_max_bytes(4096 - output.len() as u32);
        let response = read.send().promise.await?;
        let bytes = response.get()?.get_data()?;
        output.extend_from_slice(bytes);
        if bytes.is_empty() || output.ends_with(b"\n") {
            return String::from_utf8(output).map_err(failed);
        }
    }
    Err(failed("probe report exceeds 4096 bytes"))
}

async fn check_supervisor(child: &process::Client, expected: &str) -> capnp::Result<()> {
    let report = read_report(child).await?;
    let status = child
        .wait_request()
        .send()
        .promise
        .await?
        .get()?
        .get_exit_code();
    if report != expected || status != 0 {
        return Err(failed(format!("supervisor exited {status}: {report:?}")));
    }
    print!("{report}");
    Ok(())
}

async fn keep_publisher(child: Option<process::Client>) -> capnp::Result<()> {
    if let Some(child) = child {
        // PID0 retains the owning Process while A serves requests.
        let response = child.wait_request().send().promise.await?;
        return Err(failed(format!(
            "publisher exited {}",
            response.get()?.get_exit_code()
        )));
    }
    Ok(())
}

static SESSION: Mutex<Option<system::PreparedSession>> = Mutex::new(None);

impl Guest for Probe {
    async fn initialize() -> Result<(), BootError> {
        let session = system::prepare_session(|membrane| async move {
            let root = std::env::var("WW_ROOT").map_err(failed)?;
            let root = Path::new(&root);
            let config = std::fs::read(root.join("etc/remote-executor.json"))?;
            let config: Config = serde_json::from_slice(&config).map_err(failed)?;
            if let Config::Supervisor {
                provisioned,
                substituted,
                bytecode_cid,
                delegation_worker_cid,
            } = &config
            {
                if launch_supervisor(&membrane, provisioned, substituted, bytecode_cid, true, None)
                    .await?
                    .is_some()
                {
                    return Err(failed("substituted package received a launch grant"));
                }

                if let Some(worker_cid) = delegation_worker_cid {
                    let calls = Rc::new(Cell::new(0));
                    let sink: result_sink::Client = capnp_rpc::new_client(JobResult {
                        token: hex::decode(JOB_TOKEN).map_err(failed)?,
                        calls: calls.clone(),
                    });
                    let policy = ::membrane::MethodProfile::new()
                        .allow_method(result_sink::Client::submit_request)
                        .map_err(failed)?
                        .build();
                    let sink = ::membrane::membrane(sink, Rc::new(policy));
                    let child = launch_supervisor(
                        &membrane, provisioned, provisioned, bytecode_cid, true,
                        Some((worker_cid, sink)),
                    )
                    .await?
                    .ok_or_else(|| failed("authorized package denied"))?;
                    check_supervisor(
                        &child, "delegation verified: worker exits 37 and 38; missing Executor denied\n",
                    )
                    .await?;
                    if calls.get() != 1 {
                        return Err(failed(format!("expected one service call, got {}", calls.get())));
                    }
                } else {
                    for (grant_runtime, expected) in [
                        (true, "worker stdout and exit 37 verified\n"),
                        (false, "missing Runtime grant\n"),
                    ] {
                        let child = launch_supervisor(
                            &membrane, provisioned, provisioned, bytecode_cid, grant_runtime, None,
                        )
                        .await?
                        .ok_or_else(|| failed("authorized package denied"))?;
                        check_supervisor(&child, expected).await?;
                    }
                }
                return Ok(keep_publisher(None));
            }
            let disconnect = matches!(&config, Config::Login { expected_status, .. } if expected_status == "disconnect");
            let (child, publisher) = spawn_probe(membrane, root, config).await?;
            let report = read_report(&child).await?;
            if disconnect && report == "disconnect ready\n" {
                // The native harness kills Host B after this signal. The
                // client still owns the remote Process when PID0 reports it.
                print!("{report}");
                std::io::stdout().flush()?;
            }
            if publisher && report != "published\n" {
                return Err(failed(format!("publisher failed: {report:?}")));
            }
            if !publisher {
                let response = child.wait_request().send().promise.await?;
                let exit_code = response.get()?.get_exit_code();
                if exit_code != 0 {
                    return Err(failed(format!("client exited {exit_code}: {report:?}")));
                }
            }
            print!("{report}");
            Ok(keep_publisher(publisher.then_some(child)))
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
