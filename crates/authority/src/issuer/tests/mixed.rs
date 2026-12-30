//! Exercise both designations on the same generated Executor interface. Using
//! NativeExecutor here would mask leakage behind two different interface IDs.
use super::*;
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
use system_capnp::{byte_stream, executor, membrane, process, stream_listener};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

struct Backend;
impl executor::Server for Backend {
    async fn spawn(
        self: Rc<Self>,
        _: executor::SpawnParams,
        mut out: executor::SpawnResults,
    ) -> capnp::Result<()> {
        out.get().set_process(capnp_rpc::new_client(Backend));
        Ok(())
    }

    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        _: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        Ok(())
    }

    async fn with_limits(
        self: Rc<Self>,
        _: executor::WithLimitsParams,
        mut out: executor::WithLimitsResults,
    ) -> capnp::Result<()> {
        tokio::task::yield_now().await;
        out.get().set_executor(capnp_rpc::new_client(Backend));
        Ok(())
    }
}

impl process::Server for Backend {
    async fn stdout(
        self: Rc<Self>,
        _: process::StdoutParams,
        mut out: process::StdoutResults,
    ) -> capnp::Result<()> {
        out.get().set_stream(capnp_rpc::new_client(Backend));
        Ok(())
    }
    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        _: process::WaitResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
    async fn kill(
        self: Rc<Self>,
        _: process::KillParams,
        _: process::KillResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

impl byte_stream::Server for Backend {
    async fn read(
        self: Rc<Self>,
        _: byte_stream::ReadParams,
        _: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

// Re-enter through a listener in the same authenticated session.
impl stream_listener::Server for Backend {
    async fn listen(
        self: Rc<Self>,
        params: stream_listener::ListenParams,
        _: stream_listener::ListenResults,
    ) -> capnp::Result<()> {
        params
            .get()?
            .get_executor()?
            .executable_cid_request()
            .send()
            .promise
            .await?;
        Ok(())
    }
}

#[derive(Default)]
struct Mixed {
    exports: Vec<(&'static str, executor::Client)>,
    methods: HashSet<MethodKey>,
}

impl Mixed {
    fn export(
        &mut self,
        name: &'static str,
        client: executor::Client,
        executor: MethodProfile<executor::Client>,
        process: MethodProfile<process::Client>,
        stream: MethodProfile<byte_stream::Client>,
    ) {
        let (grant, methods) = guard_executor(client, executor, process, stream);
        self.methods.extend(methods);
        self.exports.push((name, grant));
    }
}

impl membrane::Server for Mixed {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut out: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = out.get();
        grant
            .reborrow()
            .init_network()
            .get_stream()
            .set_listener(capnp_rpc::new_client(Backend));
        let mut extras = grant.init_extras(self.exports.len() as u32);
        for (i, (name, client)) in self.exports.iter().enumerate() {
            let mut export = extras.reborrow().get(i as u32);
            export.set_name(*name);
            export
                .init_cap()
                .set_as_capability(client.client.hook.add_ref());
        }
        Ok(())
    }
}

type Terminal = auth_capnp::terminal::Client<auth_capnp::opaque_session::Owned>;

fn remote(terminal: Terminal) -> Terminal {
    let (a, b) = tokio::io::duplex(8192);
    let network = |stream, side| {
        let (r, w) = tokio::io::split(stream);
        Box::new(VatNetwork::new(
            r.compat(),
            w.compat_write(),
            side,
            Default::default(),
        ))
    };
    let server = call_guard::rpc_system(network(a, Side::Server), Some(terminal.client));
    let mut client = call_guard::rpc_system(network(b, Side::Client), None);
    let remote = client.bootstrap(Side::Server);
    tokio::task::spawn_local(server);
    tokio::task::spawn_local(client);
    remote
}

fn denied<T>(result: capnp::Result<T>) {
    let err = result.err().expect("method leaked from another grant");
    assert_eq!(
        call_failure_code(&err),
        Some(CallFailureCode::PermissionDenied),
        "{err}"
    );
}

async fn mixed_login(
    inspectable: &'static str,
    derivable: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut mixed = Mixed::default();
    let first: executor::Client = capnp_rpc::new_client(Backend);
    let second: executor::Client = capnp_rpc::new_client(Backend);
    mixed.export(
        inspectable,
        first.clone(),
        MethodProfile::new()
            .allow_method(executor::Client::spawn_request)?
            .allow_method(executor::Client::executable_cid_request)?,
        MethodProfile::new()
            .allow_method(process::Client::stdout_request)?
            .allow_method(process::Client::wait_request)?,
        MethodProfile::new().allow_method(byte_stream::Client::read_request)?,
    );
    mixed.export(
        derivable,
        second.clone(),
        MethodProfile::new()
            .allow_method(executor::Client::spawn_request)?
            .allow_method(executor::Client::with_limits_request)?,
        MethodProfile::new()
            .allow_method(process::Client::stdout_request)?
            .allow_method(process::Client::kill_request)?,
        MethodProfile::new().allow_method(byte_stream::Client::close_request)?,
    );
    // Export narrower aliases of the very same hooks. The export table
    // must keep each independent guard, even when it recognizes the target.
    mixed.export(
        "spawn",
        second,
        MethodProfile::new().allow_method(executor::Client::spawn_request)?,
        MethodProfile::new(),
        MethodProfile::new(),
    );
    mixed.export(
        "inspect",
        first,
        MethodProfile::new().allow_method(executor::Client::executable_cid_request)?,
        MethodProfile::new(),
        MethodProfile::new(),
    );

    // The recipient profile allows the union. Neither executor can rely
    // on this shared recursive guard to enforce its own narrower policy.
    let mut methods = std::mem::take(&mut mixed.methods);
    methods.extend(
        MethodProfile::new()
            .allow_method(membrane::Client::graft_request)?
            .method_keys(),
    );
    methods.extend(
        MethodProfile::new()
            .allow_method(stream_listener::Client::listen_request)?
            .method_keys(),
    );
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let id = key.verifying_key().to_bytes();
    let (_tx, rx) = watch::channel(epoch(1));
    let policy = KeyMethodAuthorization::new(rx.clone(), [(id, "mixed".into(), methods)]);
    let session: membrane::Client = capnp_rpc::new_client(mixed);
    let terminal = remote(capnp_rpc::new_client(TerminalServer::with_policy(
        Box::new(policy.clone()),
        auth_capnp::opaque_session::Client {
            client: session.client,
        },
        SigningDomain::terminal_membrane(),
        rx,
    )));
    let mut login = terminal.login_request();
    login
        .get()
        .set_signer(capnp_rpc::new_client(TestSigner::from_ed25519(&key)));
    let reply = login.send().promise.await?;
    assert_eq!(reply.get()?.get_status()?, auth_capnp::LoginStatus::Granted);
    let session = membrane::Client {
        client: reply.get()?.get_session()?.client,
    };
    let response = session.graft_request().send().promise.await?;
    let extras = response.get()?.get_extras()?;
    let reader: executor::Client = crate::get_extra(&extras, inspectable)?;
    let controller: executor::Client = crate::get_extra(&extras, derivable)?;
    let inspect: executor::Client = crate::get_extra(&extras, "inspect")?;

    let spawn_only: executor::Client = crate::get_extra(&extras, "spawn")?;
    spawn_only.spawn_request().send().promise.await?;
    denied(spawn_only.executable_cid_request().send().promise.await);
    denied(spawn_only.with_limits_request().send().promise.await);

    inspect.executable_cid_request().send().promise.await?;
    denied(inspect.spawn_request().send().promise.await);
    denied(inspect.with_limits_request().send().promise.await);
    reader.executable_cid_request().send().promise.await?;
    let rejected = reader.with_limits_request().send();
    let attempted = rejected.pipeline.get_executor().spawn_request().send();
    denied(rejected.promise.await);
    denied(attempted.promise.await);
    denied(controller.executable_cid_request().send().promise.await);

    let derive = controller.with_limits_request().send();
    let child = derive.pipeline.get_executor();
    let denied_inspect = child.executable_cid_request().send();
    let spawn = child.spawn_request().send();
    let tree = spawn.pipeline.get_process();
    let output = tree.stdout_request().send();
    let stream = output.pipeline.get_stream();
    let denied_read = stream.read_request().send();
    let close = stream.close_request().send();
    denied(denied_inspect.promise.await);
    denied(denied_read.promise.await);
    close.promise.await?;
    denied(tree.wait_request().send().promise.await);
    tree.kill_request().send().promise.await?;

    let derived = derive.promise.await?.get()?.get_executor()?;
    denied(derived.executable_cid_request().send().promise.await);
    let listener = response.get()?.get_network()?.get_stream().get_listener()?;
    let forward = |executor| {
        let mut request = listener.listen_request();
        request.get().set_executor(executor);
        request.send().promise
    };
    forward(reader.clone()).await?;
    denied(forward(derived.clone()).await);

    let process = reader
        .spawn_request()
        .send()
        .promise
        .await?
        .get()?
        .get_process()?;
    process.wait_request().send().promise.await?;
    denied(process.kill_request().send().promise.await);
    let stdout = process
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    stdout.read_request().send().promise.await?;
    denied(stdout.close_request().send().promise.await);

    let again = session.graft_request().send().promise.await?;
    let repeated: executor::Client = crate::get_extra(&again.get()?.get_extras()?, derivable)?;
    denied(repeated.executable_cid_request().send().promise.await);

    assert!(policy.revoke(&id));
    for err in [
        derived.spawn_request().send().promise.await.err(),
        stdout.read_request().send().promise.await.err(),
        tree.kill_request().send().promise.await.err(),
    ] {
        assert_eq!(
            call_failure_code(&err.unwrap()),
            Some(CallFailureCode::TargetRevoked)
        );
    }
    Ok(())
}

#[tokio::test]
async fn authenticated_session_preserves_per_executor_permissions() {
    tokio::task::LocalSet::new()
        .run_until(async {
            mixed_login("wasm", "native").await.unwrap();
            mixed_login("native", "wasm").await.unwrap();
        })
        .await;
}
