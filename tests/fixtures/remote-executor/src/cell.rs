use capnp::capability::{Client as AnyClient, FromClientHook};
use membrane::{call_failure_code, CallFailureCode, MethodKey, MethodProfile};
use system::auth_capnp::{authority_policy, signer, terminal, LoginStatus};
use system::system_capnp::{
    byte_stream, executor, membrane as graft, process, vat_client, vat_listener,
};

use super::{failed, Membrane, LOGIN_SIGNER, WORKER};

#[path = "callback_client.rs"]
mod callback_client;
#[path = "delegation.rs"]
mod delegation;
#[path = "lifetime_client.rs"]
mod lifetime_client;

const PROTOCOL: &str = "remote-executor-checkpoint";

pub(super) async fn run(membrane: Membrane) -> capnp::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let grant = membrane.graft_request().send().promise.await?;
    let grant = grant.get()?;
    match args.as_slice() {
        [role, root, worker_cid] if role == "delegate" => {
            return delegation::supervise(&grant, root, worker_cid).await;
        }
        [role, worker_cid] if role == "anchor" => {
            return delegation::anchor(&grant, worker_cid).await;
        }
        _ => {}
    }
    if let [role, root] = args.as_slice() {
        if role == "supervise" {
            let bytes = std::fs::read(format!("/ipfs/{root}/worker.wasm")).map_err(failed)?;
            if !grant.has_runtime() {
                println!("missing Runtime grant");
                return Ok(());
            }
            let mut load = grant.get_runtime()?.load_request();
            load.get().set_wasm(&bytes);
            let worker = load.send().promise.await?.get()?.get_executor()?;
            let child = spawn_worker(&worker).await?;
            check_output(&child, b"remote worker\x00\xff\n", 37).await?;
            println!("worker stdout and exit 37 verified");
            return Ok(());
        }
    }
    if grant.has_runtime() || grant.has_identity() {
        return Err(failed("ordinary Cell received Runtime or Identity"));
    }
    let vat = grant.get_network()?.get_vat();
    let extras = grant.get_extras()?;
    match args.as_slice() {
        [role, recipient, policy @ ..]
            if role == "publish"
                && (policy.len() <= 1 || (policy.len() == 2 && policy[1] == "lifetime-io")) =>
        {
            let worker = system::get_extra(&extras, WORKER).map_err(failed)?;
            publish(
                vat.get_listener()?,
                worker,
                recipient,
                policy.first().map(String::as_str),
                policy.len() == 2,
            )
            .await
        }
        [role, peer, expected_cid, case, job_prefix @ ..]
            if role == "login" && job_prefix.len() <= 1 =>
        {
            let signer = system::get_extra(&extras, LOGIN_SIGNER).map_err(failed)?;
            login(
                vat.get_dialer()?,
                signer,
                peer,
                expected_cid,
                case,
                job_prefix.first().map(String::as_str),
            )
            .await
        }
        _ => Err(failed("unexpected remote-executor Cell arguments")),
    }
}

fn write_profile(
    mut profile: system::auth_capnp::method_profile::Builder<'_>,
    name: &str,
    methods: &[MethodKey],
) {
    profile.set_name(name);
    let mut allowed = profile.init_methods(methods.len() as u32);
    for (index, method) in methods.iter().enumerate() {
        let mut entry = allowed.reborrow().get(index as u32);
        entry.set_interface_id(method.interface_id);
        entry.set_ordinal(method.method_id);
    }
}

fn set_policy(
    mut policy: authority_policy::Builder<'_>,
    recipient: &str,
    spawn_recipient: Option<&str>,
    lifetime_io: bool,
) -> capnp::Result<()> {
    let inspect = MethodProfile::new()
        .allow_method(executor::Client::bytecode_cid_request)
        .map_err(failed)?;
    let count = 1 + u32::from(spawn_recipient.is_some());
    let mut profiles = policy.reborrow().init_profiles(count);
    write_profile(
        profiles.reborrow().get(0),
        "inspect",
        &inspect.method_keys(),
    );
    if spawn_recipient.is_some() {
        let mut methods = inspect
            .allow_method(executor::Client::spawn_request)
            .map_err(failed)?
            .method_keys();
        methods.extend(
            MethodProfile::new()
                .allow_method(process::Client::stdout_request)
                .and_then(|profile| profile.allow_method(process::Client::wait_request))
                .map_err(failed)?
                .method_keys(),
        );
        if lifetime_io {
            methods.extend(
                MethodProfile::new()
                    .allow_method(process::Client::stdin_request)
                    .map_err(failed)?
                    .method_keys(),
            );
            methods.extend(
                MethodProfile::new()
                    .allow_method(byte_stream::Client::write_request)
                    .map_err(failed)?
                    .method_keys(),
            );
        }
        methods.extend(
            MethodProfile::new()
                .allow_method(byte_stream::Client::read_request)
                .map_err(failed)?
                .method_keys(),
        );
        write_profile(profiles.get(1), "spawn", &methods);
    }
    let mut recipients = policy.init_recipients(count);
    let mut inspect_entry = recipients.reborrow().get(0);
    inspect_entry.set_profile("inspect");
    inspect_entry.set_verifying_key(&hex::decode(recipient).map_err(failed)?);
    if let Some(key) = spawn_recipient {
        let mut spawn_entry = recipients.get(1);
        spawn_entry.set_profile("spawn");
        spawn_entry.set_verifying_key(&hex::decode(key).map_err(failed)?);
    }
    Ok(())
}

async fn publish(
    listener: vat_listener::Client,
    worker: executor::Client,
    recipient: &str,
    spawn_recipient: Option<&str>,
    lifetime_io: bool,
) -> capnp::Result<()> {
    let mut request = listener.serve_authenticated_request();
    let mut params = request.get();
    params.set_protocol(PROTOCOL);
    params
        .reborrow()
        .init_cap()
        .set_as_capability(worker.client.hook);
    set_policy(
        params.init_policy(),
        recipient,
        spawn_recipient,
        lifetime_io,
    )?;
    request
        .send()
        .promise
        .await
        .map_err(|error| failed(format!("VatListener.serveAuthenticated: {error}")))?;
    println!("published");
    std::future::pending().await
}

async fn login(
    dialer: vat_client::Client,
    signer: signer::Client,
    peer: &str,
    expected_cid: &str,
    case: &str,
    job_prefix: Option<&str>,
) -> capnp::Result<()> {
    let peer = hex::decode(peer).map_err(failed)?;
    let mut request = dialer.dial_request();
    request.get().set_peer(&peer);
    request.get().set_protocol(PROTOCOL);
    let connection = request
        .send()
        .promise
        .await
        .map_err(|error| failed(format!("VatClient.dial: {error}")))?;
    let client: AnyClient = connection.get()?.get_cap().get_as_capability()?;
    let terminal = terminal::Client::<executor::Owned>::new(client.hook);
    let mut login = terminal.login_request();
    login.get().set_signer(signer);
    let result = login
        .send()
        .promise
        .await
        .map_err(|error| failed(format!("Terminal.login: {error}")))?;
    let result = result.get()?;
    let status = result.get_status()?;
    match (case, status, result.has_session()) {
        ("denied", LoginStatus::Denied, false) => println!("denied without session"),
        (
            "granted" | "inspect" | "spawn" | "callback" | "lifetimes" | "disconnect",
            LoginStatus::Granted,
            true,
        ) => {
            let worker = result.get_session()?;
            check_executor(&worker, expected_cid).await?;
            match case {
                "inspect" => {
                    expect_denied("Executor.spawn", spawn_worker(&worker).await)?;
                    println!("verified bytecodeCid {expected_cid}; withLimits and spawn denied");
                }
                "spawn" => {
                    let child = spawn_worker(&worker)
                        .await
                        .map_err(|error| failed(format!("Executor.spawn: {error}")))?;
                    check_worker(&child, b"remote worker\x00\xff\n", 37).await?;
                    println!("verified bytecodeCid {expected_cid}; withLimits denied; worker stdout and exit 37 verified");
                }
                "callback" => {
                    let prefix = job_prefix.ok_or_else(|| failed("missing job token prefix"))?;
                    callback_client::run(&worker, &peer, prefix).await?;
                }
                "lifetimes" => lifetime_client::run(&worker).await?,
                "disconnect" => lifetime_client::await_disconnect(&worker).await?,
                _ => println!("verified bytecodeCid {expected_cid}; withLimits denied"),
            }
        }
        (_, _, has_session) => {
            return Err(failed(format!(
                "Terminal.login returned {status:?} (session={has_session}) for case {case}"
            )));
        }
    }
    Ok(())
}

fn expect_denied<T>(method: &str, result: capnp::Result<T>) -> capnp::Result<()> {
    match result {
        Err(error) if call_failure_code(&error) == Some(CallFailureCode::PermissionDenied) => {
            Ok(())
        }
        Err(error) => Err(failed(format!("{method}: {error}"))),
        Ok(_) => Err(failed(format!("{method} unexpectedly succeeded"))),
    }
}

async fn check_executor(worker: &executor::Client, expected_cid: &str) -> capnp::Result<()> {
    check_bytecode(worker, expected_cid).await?;
    expect_denied(
        "Executor.withLimits",
        worker.with_limits_request().send().promise.await,
    )
}

async fn check_bytecode(worker: &executor::Client, expected_cid: &str) -> capnp::Result<()> {
    let response = worker
        .bytecode_cid_request()
        .send()
        .promise
        .await
        .map_err(|error| failed(format!("Executor.bytecodeCid: {error}")))?;
    let cid = response.get()?.get_cid()?.to_str().map_err(failed)?;
    if cid != expected_cid {
        return Err(failed(format!(
            "bytecodeCid {cid}, expected {expected_cid}"
        )));
    }
    Ok(())
}

// The runtime-free worker uses stdio only. This bootstrap serves no methods.
struct EmptyWorkerGrant;
impl graft::Server for EmptyWorkerGrant {}

async fn spawn_worker(worker: &executor::Client) -> capnp::Result<process::Client> {
    let mut spawn = worker.spawn_request();
    spawn
        .get()
        .set_membrane(capnp_rpc::new_client(EmptyWorkerGrant));
    spawn.send().promise.await?.get()?.get_process()
}

async fn check_worker(
    child: &process::Client,
    expected: &[u8],
    expected_code: i32,
) -> capnp::Result<()> {
    let stdout = check_output(child, expected, expected_code).await?;
    expect_denied(
        "Process.bootstrap",
        child.bootstrap_request().send().promise.await,
    )?;
    expect_denied(
        "ByteStream.close",
        stdout.close_request().send().promise.await,
    )?;
    Ok(())
}

async fn check_output(
    child: &process::Client,
    expected: &[u8],
    expected_code: i32,
) -> capnp::Result<byte_stream::Client> {
    let stdout = child
        .stdout_request()
        .send()
        .promise
        .await
        .map_err(|error| failed(format!("Process.stdout: {error}")))?
        .get()?
        .get_stream()?;
    let mut output = Vec::new();
    loop {
        let mut read = stdout.read_request();
        read.get().set_max_bytes(4);
        let chunk = read
            .send()
            .promise
            .await
            .map_err(|error| failed(format!("ByteStream.read: {error}")))?;
        let bytes = chunk.get()?.get_data()?;
        if bytes.is_empty() {
            break;
        }
        output.extend_from_slice(bytes);
        if output.len() > 4096 {
            return Err(failed("worker stdout exceeded 4096 bytes"));
        }
    }
    if output != expected {
        return Err(failed(format!(
            "unexpected worker stdout: {:?}",
            String::from_utf8_lossy(&output)
        )));
    }
    let wait = child
        .wait_request()
        .send()
        .promise
        .await
        .map_err(|error| failed(format!("Process.wait: {error}")))?;
    let code = wait.get()?.get_exit_code();
    if code != expected_code {
        return Err(failed(format!(
            "worker exit code {code}, expected {expected_code}"
        )));
    }
    Ok(stdout)
}
