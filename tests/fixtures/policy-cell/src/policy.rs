//! An ordinary Cell. Only PID0 and the native test harness receive its export.
use crate::registration_capnp::policy_service;
use crate::{
    failed,
    fixture_capnp::{barrier, leaf, service},
};
use ::membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{fs, io::Write, path::PathBuf, rc::Rc};
use system::system_capnp::{auth_policy, execution_issuer, executor, membrane, runtime, stat};

enum Execution {
    Runtime(runtime::Client),
    Executor(executor::Client),
}

fn expect_rejection<T>(result: capnp::Result<T>, reason: &str) -> capnp::Result<()> {
    match result {
        Err(error) if error.to_string().contains(reason) => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(failed(format!("expected {reason}"))),
    }
}

// Keep the issuer entirely inside the policy. Require the precise pending
// error so a disconnected or broken capability cannot satisfy the probe.
async fn stage(issuer: execution_issuer::Client, image: Option<&[u8]>) -> capnp::Result<Execution> {
    let mut request = issuer.runtime_request();
    request.get().init_scope().init_wasm().set_any(());
    let response = request.send().promise.await;
    if let Some(bytes) = image {
        expect_rejection(response, "general execution withheld")?;
        let mut other = issuer.executor_request();
        other.get().init_executable().set_bytecode(b"other");
        expect_rejection(other.send().promise.await, "image withheld")?;
        let mut request = issuer.executor_request();
        request.get().init_executable().set_bytecode(bytes);
        let executor = request.send().promise.await?.get()?.get_executor()?;
        expect_rejection(
            executor.executable_cid_request().send().promise.await,
            "inactive execution grant",
        )?;
        Ok(Execution::Executor(executor))
    } else {
        let runtime = response?.get()?.get_runtime()?;
        expect_rejection(
            system::load_bytecode(&runtime, b"\0asm\x0d\0\x01\0").await,
            "inactive execution grant",
        )?;
        Ok(Execution::Runtime(runtime))
    }
}

// Native replacement-policy reference mode. Stock PID0 forwards the
// operator's route and exact manifest CID through WW_NATIVE_PROFILE.
async fn stage_native(
    issuer: execution_issuer::Client,
    selection: Option<&str>,
) -> capnp::Result<Execution> {
    let selection = selection.ok_or_else(|| failed("missing WW_NATIVE_PROFILE"))?;
    let (route, cid) = selection
        .split_once(':')
        .ok_or_else(|| failed("invalid WW_NATIVE_PROFILE"))?;
    let manifest = hex::decode(cid).map_err(failed)?;
    match route {
        "runtime" => {
            let mut request = issuer.runtime_request();
            let scope = request.get().init_scope();
            let mut image = scope.init_containers().init_only(1).get(0);
            image.set_manifest(&manifest);
            image.set_platform("linux/arm64");
            let reply = request.send().promise.await?;
            Ok(Execution::Runtime(reply.get()?.get_runtime()?))
        }
        "direct" | "once" => {
            let mut request = issuer.executor_request();
            request.get().set_single_use(route == "once");
            let mut image = request.get().init_executable().init_container();
            image.set_manifest(&manifest);
            image.set_platform("linux/arm64");
            let reply = request.send().promise.await?;
            Ok(Execution::Executor(reply.get()?.get_executor()?))
        }
        _ => Err(failed("invalid native route")),
    }
}

// Runtime.pull reference mode. No separate acquisition capability exists:
// the policy requests a Runtime with the Host's acquisition flags.
async fn stage_pull(issuer: execution_issuer::Client) -> capnp::Result<Execution> {
    let mut request = issuer.runtime_request();
    let mut scope = request.get().init_scope();
    scope.reborrow().init_wasm().set_any(());
    scope.set_acquire_wasm(true);
    scope.reborrow().init_containers().set_any(());
    scope.set_acquire_containers(true);
    let reply = request.send().promise.await?;
    Ok(Execution::Runtime(reply.get()?.get_runtime()?))
}

struct Grants {
    executor_name: &'static str,
    peer: Vec<u8>,
    command_path: Vec<Vec<u8>>,
    stat: Option<stat::Client>,
    service: service::Client,
    execution: Option<Execution>,
    application: Option<(&'static str, executor::Client)>,
}

impl membrane::Server for Grants {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer);
        system::set_command_path(grant.reborrow(), &self.command_path)?;
        if let Some(stat) = &self.stat {
            grant.set_stat(stat.clone());
        }
        if let Some(Execution::Runtime(runtime)) = &self.execution {
            grant.set_runtime(runtime.clone());
        }
        let executor = matches!(self.execution, Some(Execution::Executor(_)));
        let mut extras =
            grant.init_extras(1 + u32::from(executor) + u32::from(self.application.is_some()));
        if let Some((name, client)) = &self.application {
            let mut item = extras.reborrow().get(1 + u32::from(executor));
            item.set_name(*name);
            item.init_cap()
                .set_as_capability(client.client.clone().hook);
        }
        if let Some(Execution::Executor(executor)) = &self.execution {
            let mut export = extras.reborrow().get(1);
            export.set_name(self.executor_name);
            export
                .init_cap()
                .set_as_capability(executor.client.clone().hook);
        }
        let mut extra = extras.get(0);
        extra.set_name("service");
        extra
            .init_cap()
            .set_as_capability(self.service.client.clone().hook);
        Ok(())
    }
}

fn read_only(service: service::Client) -> capnp::Result<service::Client> {
    let open = MethodProfile::new()
        .allow_method(service::Client::open_request)
        .map_err(failed)?;
    let read = MethodProfile::new()
        .allow_method(leaf::Client::read_request)
        .map_err(failed)?;
    let allowed = read
        .method_keys()
        .into_iter()
        .fold(open.build(), |methods, key| {
            methods.allow(key.interface_id, key.method_id)
        });
    Ok(membrane_with_guarded_handoff(service, Rc::new(allowed)))
}

struct Policy {
    // Fixture data consists of two canonical IDs and four public login keys.
    users: [Vec<u8>; 6],
    mode: String,
    stock: bool,
    image: Option<Vec<u8>>,
    native: Option<String>,
    source: Grants,
    barrier: Option<barrier::Client>,
}

impl policy_service::Server for Policy {
    async fn ready(
        self: capnp::capability::Rc<Self>,
        _: policy_service::ReadyParams,
        _: policy_service::ReadyResults,
    ) -> capnp::Result<()> {
        // The promised export resolves only after configuration and graft.
        Ok(())
    }
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: capnp::capability::Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let source = &self.source;
        let [alice, bob, first, second, third, replacement] = &self.users;
        let params = params.get()?;
        let key = params.get_verifying_key()?;
        let grant_execution = matches!(
            self.mode.as_str(),
            "general" | "images" | "shared" | "pending-general" | "rotated-general"
        );
        if params.has_execution() != (self.stock || grant_execution) {
            return Err(failed("unexpected execution issuer presence"));
        }
        // Signal the harness through Alice's existing service, then keep
        // her second authorization in flight until policy exit or epoch retirement.
        if matches!(self.mode.as_str(), "exit" | "recovery" | "pending-general") && key == second {
            let response = source.service.open_request().send().promise.await?;
            let mut write = response.get()?.get_leaf()?.write_request();
            write.get().set_value(42);
            write.send().promise.await?;
            return std::future::pending().await;
        }
        if key == third {
            match self.mode.as_str() {
                "exit" => std::process::exit(42),
                "exit-zero" => std::process::exit(0),
                _ => {}
            }
        }
        let native = matches!(
            self.mode.as_str(),
            "native" | "native-swapped" | "native-pull" | "native-swapped-pull"
        );
        let pull = matches!(
            self.mode.as_str(),
            "pull" | "pull-swapped" | "native-pull" | "native-swapped-pull"
        );
        let mut deny = || results.get().init_decision().set_denied(());
        let (id, stat, service, native_execution, pull_role) = if matches!(
            self.mode.as_str(),
            "pull" | "pull-swapped"
        ) {
            match (self.mode.as_str(), key) {
                ("pull", key) if key == first || key == second => (
                    alice,
                    source.stat.clone(),
                    source.service.clone(),
                    false,
                    true,
                ),
                ("pull", key) if key == third => (
                    bob,
                    None,
                    read_only(source.service.clone())?,
                    false,
                    false,
                ),
                ("pull-swapped", key) if key == third => (
                    bob,
                    source.stat.clone(),
                    source.service.clone(),
                    false,
                    true,
                ),
                ("pull-swapped", key) if key == second => (
                    alice,
                    None,
                    read_only(source.service.clone())?,
                    false,
                    false,
                ),
                _ => {
                    deny();
                    return Ok(());
                }
            }
        } else if matches!(
            self.mode.as_str(),
            "native-pull" | "native-swapped-pull"
        ) {
            match (self.mode.as_str(), key) {
                ("native-pull", key) if key == first || key == second => (
                    alice,
                    source.stat.clone(),
                    source.service.clone(),
                    true,
                    false,
                ),
                ("native-pull", key) if key == third => (
                    bob,
                    source.stat.clone(),
                    source.service.clone(),
                    false,
                    true,
                ),
                ("native-swapped-pull", key) if key == third => (
                    bob,
                    source.stat.clone(),
                    source.service.clone(),
                    true,
                    false,
                ),
                ("native-swapped-pull", key) if key == second => (
                    alice,
                    source.stat.clone(),
                    source.service.clone(),
                    false,
                    true,
                ),
                _ => {
                    deny();
                    return Ok(());
                }
            }
        } else if native {
            match (self.mode.as_str(), key) {
                ("native", key) if key == first || key == second => (
                    alice,
                    source.stat.clone(),
                    source.service.clone(),
                    true,
                    false,
                ),
                ("native", key) if key == third => (
                    bob,
                    None,
                    read_only(source.service.clone())?,
                    false,
                    false,
                ),
                ("native-swapped", key) if key == third => (
                    bob,
                    source.stat.clone(),
                    source.service.clone(),
                    true,
                    false,
                ),
                ("native-swapped", key) if key == second => (
                    alice,
                    None,
                    read_only(source.service.clone())?,
                    false,
                    false,
                ),
                _ => {
                    deny();
                    return Ok(());
                }
            }
        } else {
            let active = if matches!(self.mode.as_str(), "rotated" | "rotated-general") {
                replacement
            } else {
                first
            };
            // Before rotation, the two surviving credentials have opposite
            // roles. Rotation also removes the first credential.
            let (writer, reader) = if self.mode == "recovery" {
                (third, replacement)
            } else {
                (second, third)
            };
            let (id, stat, service) = if key == active || key == writer {
                (alice, source.stat.clone(), source.service.clone())
            } else if key == reader {
                (bob, None, read_only(source.service.clone())?)
            } else {
                deny();
                return Ok(());
            };
            (id, stat, service, false, false)
        };
        if let Some(barrier) = &self.barrier {
            barrier.entered_request().send().promise.await?;
        }
        let execution = if pull && pull_role {
            Some(stage_pull(params.get_execution()?).await?)
        } else if native && native_execution {
            Some(stage_native(params.get_execution()?, self.native.as_deref()).await?)
        } else if grant_execution && (id == alice || self.mode == "shared") {
            Some(stage(params.get_execution()?, self.image.as_deref()).await?)
        } else {
            None
        };
        let application = if self.mode == "applications" {
            let name = if id == alice {
                "glia.source"
            } else {
                "glia.wat"
            };
            let client: executor::Client = system::get_extra(&params.get_applications()?, name)?;
            expect_rejection(
                client.executable_cid_request().send().promise.await,
                "inactive execution grant",
            )?;
            Some((name, client))
        } else {
            None
        };
        let mut grant = results.get().init_decision().init_granted();
        grant
            .reborrow()
            .init_user_id()
            .set_bytes(if self.mode == "malformed" { &[] } else { id });
        grant.set_session(capnp_rpc::new_client(Grants {
            executor_name: if native {
                "command.executor"
            } else {
                "command"
            },
            peer: source.peer.clone(),
            // In the stock replacement case only Bob receives the search path.
            command_path: if id == bob {
                source.command_path.clone()
            } else {
                Vec::new()
            },
            stat,
            service,
            execution,
            application,
        }));
        Ok(())
    }
}

fn stock_service(
    grant: membrane::graft_results::Reader<'_>,
    mode: &str,
) -> capnp::Result<service::Client> {
    let network = grant.get_network()?;
    let stream = network.get_stream();
    let vat = network.get_vat();
    let routing = grant.get_routing()?;
    // Check the bootstrap itself before resolving the promised export.
    if grant.has_identity() || grant.get_peer_id()?.is_empty() {
        return Err(failed("expected peerId without node signing authority"));
    }
    // The exit cases omit the HTTP listener.
    if !grant.has_authority()
        || !stream.has_listener()
        || !stream.has_dialer()
        || !vat.has_listener()
        || !vat.has_dialer()
        || network.get_http().has_listener() != matches!(mode, "normal" | "general")
        || network.get_http().has_dialer()
        || !routing.has_finder()
        || !routing.has_announcer()
        || !grant.get_extras()?.is_empty()
    {
        return Err(failed("unexpected stock policy authority"));
    }
    Ok(crate::shared::service())
}

pub(super) async fn run() -> capnp::Result<()> {
    // Test PID0 supplies fixture data in argv. Stock PID0 only identifies
    // the effective FHS. File names and contents belong to this policy.
    let mut args = std::env::args().skip(1);
    let (users, mode, stock, native) = if let Some(users) = args.next() {
        (
            users,
            args.next().ok_or_else(|| failed("missing mode"))?,
            false,
            None,
        )
    } else {
        let root = PathBuf::from(std::env::var("WW_ROOT").map_err(failed)?);
        (
            fs::read_to_string(root.join("etc/users"))?,
            fs::read_to_string(root.join("etc/mode"))?,
            true,
            std::env::var("WW_NATIVE_PROFILE").ok(),
        )
    };
    let users = users
        .split_whitespace()
        .map(hex::decode)
        .collect::<Result<Vec<_>, _>>()
        .map_err(failed)?
        .try_into()
        .map_err(|_| failed("expected two IDs and four keys"))?;
    let image = args.next().map(hex::decode).transpose().map_err(failed)?;

    // Exceed the Process stdout pipe before exporting. A kernel that waits
    // for registration before draining output would time out here.
    if stock && mode == "normal" {
        std::io::stdout().write_all(&vec![b'.'; 96 * 1024])?;
        std::io::stdout().flush()?;
    }

    // A Host can send ready() while the policy is still awaiting its graft.
    // Queue calls behind the same initialization that supplies authorize().
    let (send, receive) = futures_channel::oneshot::channel::<Policy>();
    let export: policy_service::Client = capnp_rpc::new_future_client(async move {
        let policy = receive
            .await
            .map_err(|_| failed("policy initialization failed"))?;
        Ok(capnp_rpc::new_client(policy))
    });
    system::serve(export.client, |bootstrap: membrane::Client| async move {
        let response = bootstrap.graft_request().send().promise.await?;
        let grant = response.get()?;
        let extras = grant.get_extras()?;
        if !grant.has_stat() || grant.has_runtime() {
            return Err(failed("unexpected policy authority"));
        }
        let pending = mode == "pending";
        let service = if stock {
            stock_service(grant, &mode)?
        } else {
            if grant.has_identity()
                || grant.has_network()
                || grant.has_routing()
                || grant.has_authority()
                || extras.len() != 1 + u32::from(pending)
            {
                return Err(failed("unexpected test PID0 authority"));
            }
            system::get_extra(&extras, "service")?
        };
        let command_path = if stock && mode == "general" {
            let root = PathBuf::from(std::env::var("WW_ROOT").map_err(failed)?);
            let priority = fs::read(root.join("etc/priority"))?;
            let mut path = system::command_path(grant)?;
            path.insert(0, priority);
            path
        } else {
            Vec::new()
        };
        let source = Grants {
            executor_name: "command",
            command_path,
            peer: grant.get_peer_id()?.to_vec(),
            stat: Some(grant.get_stat()?),
            service,
            execution: None,
            application: None,
        };
        let barrier = pending
            .then(|| system::get_extra(&extras, "barrier"))
            .transpose()?;
        if mode == "fail-start" {
            return Err(failed("fixture failed before readiness"));
        }
        send.send(Policy {
            users,
            mode,
            stock,
            image,
            native,
            source,
            barrier,
        })
        .map_err(|_| failed("policy export dropped"))?;
        if !stock {
            println!("ready");
            std::io::stdout().flush()?;
        }
        std::future::pending().await
    })
    .await
}
