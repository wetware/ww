//! Focused real-WASM probes for the constructive child-authority harness.
//!
//! Each invocation emits exactly one JSON line on stdout. Probe modes are
//! deliberately independent so a failure says which reacquisition path worked.

use std::cell::Cell;
use std::io::IsTerminal;
use std::rc::Rc;

use capnp::capability::{Client as AnyClient, FromClientHook, Promise};
use capnp_rpc::pry;
use serde_json::{json, Value};
use system::{auth_capnp, http_capnp, routing_capnp, system_capnp, Guest};

#[cfg(target_arch = "wasm32")]
mod wasi {
    wit_bindgen::generate!({
        path: "../../../std/system/wit",
        world: "monotonic-random",
        generate_all,
    });
}

#[cfg(all(target_arch = "wasm32", feature = "gate2b-root"))]
mod gate2b_root_runtime {
    wit_bindgen::generate!({
        path: "../../../std/kernel/wit",
        world: "pid0",
        generate_all,
    });
}

type Membrane = system_capnp::membrane::Client;

fn random_u64() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        wasi::wasi::random::random::get_random_u64()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        rand::random::<u64>()
    }
}

fn monotonic_now() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        wasi::wasi::clocks::monotonic_clock::now()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;

        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        ORIGIN.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}
const PROVIDER_KEY: &str = "bafkreibm6jg3ux5quy7flfgn5gmxk5ubm6yur3apcu3to3d6tmjzptm2ye";

#[derive(Clone)]
struct NamedCap {
    name: String,
    cap: AnyClient,
}

struct ExtrasMembrane {
    extras: Vec<NamedCap>,
}

#[allow(refining_impl_trait)]
impl system_capnp::membrane::Server for ExtrasMembrane {
    fn graft(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::membrane::GraftParams,
        mut results: system_capnp::membrane::GraftResults,
    ) -> Promise<(), capnp::Error> {
        let mut graft = results.get();
        graft.set_peer_id(b"authority-probe-child");
        let mut extras = graft.init_extras(self.extras.len() as u32);
        for (index, extra) in self.extras.iter().enumerate() {
            let mut entry = extras.reborrow().get(index as u32);
            entry.set_name(&extra.name);
            entry.init_cap().set_as_capability(extra.cap.clone().hook);
        }
        Promise::ok(())
    }
}

fn extras_membrane(extras: Vec<NamedCap>) -> Membrane {
    capnp_rpc::new_client(ExtrasMembrane { extras })
}

fn text_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

async fn read_extras(membrane: &Membrane) -> Result<Vec<NamedCap>, capnp::Error> {
    let response = membrane.graft_request().send().promise.await?;
    let caps = response.get()?.get_extras()?;
    let mut result = Vec::with_capacity(caps.len() as usize);
    let mut names = std::collections::HashSet::with_capacity(caps.len() as usize);
    for entry in caps.iter() {
        let name = entry
            .get_name()?
            .to_str()
            .map_err(|error| capnp::Error::failed(error.to_string()))?
            .to_owned();
        if name.is_empty() {
            return Err(capnp::Error::failed(
                "capability name must not be empty".into(),
            ));
        }
        if !names.insert(name.clone()) {
            return Err(capnp::Error::failed(format!(
                "duplicate capability name '{name}'"
            )));
        }
        result.push(NamedCap {
            name,
            cap: entry
                .get_cap()
                .get_as_capability::<capnp::capability::Client>()?,
        });
    }
    Ok(result)
}

fn names(caps: &[NamedCap]) -> Vec<String> {
    caps.iter().map(|entry| entry.name.clone()).collect()
}

fn find_cap<T: FromClientHook>(caps: &[NamedCap], name: &str) -> Result<T, capnp::Error> {
    let entry = caps
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| capnp::Error::failed(format!("capability '{name}' not found")))?;
    Ok(T::new(entry.cap.clone().hook))
}

fn emit(value: Value) {
    println!("{value}");
}

fn value_or_error<T: serde::Serialize, E: std::fmt::Display>(result: Result<T, E>) -> Value {
    match result {
        Ok(value) => serde_json::to_value(value)
            .unwrap_or_else(|error| json!({"serialization_error": error.to_string()})),
        Err(error) => json!({"error": error.to_string()}),
    }
}

fn optional_result<T: serde::Serialize, E: std::fmt::Display>(
    result: Option<Result<T, E>>,
) -> Value {
    result.map(value_or_error).unwrap_or(Value::Null)
}

fn authority_presence(
    graft: system_capnp::membrane::graft_results::Reader<'_>,
) -> Result<Value, capnp::Error> {
    let network = graft.get_network()?;
    let stream = network.get_stream();
    let vat = network.get_vat();
    let http = network.get_http();
    let routing = graft.get_routing()?;
    Ok(json!({
        "stat": graft.has_stat(),
        "network": {
            "stream": {
                "listener": stream.has_listener(),
                "dialer": stream.has_dialer(),
            },
            "vat": {
                "listener": vat.has_listener(),
                "dialer": vat.has_dialer(),
            },
            "http": {
                "listener": http.has_listener(),
                "dialer": http.has_dialer(),
            },
        },
        "routing": {
            "finder": routing.has_finder(),
            "announcer": routing.has_announcer(),
        },
        "runtime": graft.has_runtime(),
        "authority": graft.has_authority(),
        "identity": graft.has_identity(),
    }))
}

async fn run_inspect_authority() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let response = membrane.graft_request().send().promise.await?;
            authority_presence(response.get()?)
        }
        .await;
        emit(match result {
            Ok(detail) => {
                json!({"mode": "inspect-authority", "ok": true, "detail": detail})
            }
            Err(error) => json!({
                "mode": "inspect-authority",
                "ok": false,
                "error": text_error(error),
            }),
        });
        Ok(())
    })
    .await
}

async fn run_enumerate() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let first = read_extras(&membrane).await;
        let second = read_extras(&membrane).await;
        emit(json!({
            "mode": "enumerate",
            "first": value_or_error(first.as_ref().map(|caps| names(caps))),
            "second": value_or_error(second.as_ref().map(|caps| names(caps))),
        }));
        Ok(())
    })
    .await
}

struct ReentrantListener;

#[allow(refining_impl_trait)]
impl system_capnp::vat_listener::Server for ReentrantListener {
    fn serve_raw(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::vat_listener::ServeRawParams,
        _results: system_capnp::vat_listener::ServeRawResults,
    ) -> Promise<(), capnp::Error> {
        let callback = pry!(pry!(params.get())
            .get_cap()
            .get_as_capability::<capnp::capability::Client>());
        let callback = system_capnp::runtime::Client::new(callback.hook);

        Promise::from_future(async move {
            let mut load = callback.load_request();
            load.get().set_wasm(&[]);
            load.send().promise.await?;
            Ok(())
        })
    }

    fn serve_authenticated(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::vat_listener::ServeAuthenticatedParams,
        _results: system_capnp::vat_listener::ServeAuthenticatedResults,
    ) -> Promise<(), capnp::Error> {
        Promise::err(capnp::Error::unimplemented(
            "authority probe only implements serveRaw".into(),
        ))
    }
}

async fn run_reentrant_callback() -> Result<(), capnp::Error> {
    let listener: system_capnp::vat_listener::Client = capnp_rpc::new_client(ReentrantListener);
    system::serve(listener.client, |_membrane: Membrane| async move {
        std::future::pending().await
    })
    .await
}

// Gate 2B deliberately keeps the application alive after its dial calls return.
// The exported grant is the same imported capability; no host substitute or
// guest forwarding VatClient is used for delegation to the second Cell.
#[derive(Default)]
struct Gate2bState {
    exports: Vec<NamedCap>,
    sessions: Vec<system_capnp::process::Client>,
    grant: Option<system_capnp::vat_client::Client>,
    exit: bool,
    waiter: Option<std::task::Waker>,
}

struct Gate2bExports(Rc<std::cell::RefCell<Gate2bState>>);

impl system_capnp::membrane::Server for Gate2bExports {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: system_capnp::membrane::GraftParams,
        mut results: system_capnp::membrane::GraftResults,
    ) -> capnp::Result<()> {
        let state = self.0.borrow();
        let mut extras = results.get().init_extras(state.exports.len() as u32);
        for (index, cap) in state.exports.iter().enumerate() {
            let mut entry = extras.reborrow().get(index as u32);
            entry.set_name(&cap.name);
            entry.init_cap().set_as_capability(cap.cap.clone().hook);
        }
        Ok(())
    }
}

struct Gate2bCommands(Rc<std::cell::RefCell<Gate2bState>>);

impl system_capnp::vat_client::Server for Gate2bCommands {
    async fn dial(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::vat_client::DialParams,
        _: system_capnp::vat_client::DialResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        match params
            .get_protocol()?
            .to_str()
            .map_err(|e| capnp::Error::failed(e.to_string()))?
        {
            "touch" => {
                let index = params.get_peer()?.first().copied().unwrap_or(0) as usize;
                let session = self
                    .0
                    .borrow()
                    .sessions
                    .get(index)
                    .cloned()
                    .ok_or_else(|| capnp::Error::failed("session not ready".into()))?;
                session.stdin_request().send().promise.await?;
            }
            "deny" => {
                let grant = self
                    .0
                    .borrow()
                    .grant
                    .clone()
                    .ok_or_else(|| capnp::Error::failed("grant not ready".into()))?;
                grant
                    .client
                    .new_call::<capnp::any_pointer::Owned, capnp::any_pointer::Owned>(
                        <system_capnp::vat_client::Client as capnp::traits::HasTypeId>::TYPE_ID,
                        u16::MAX,
                        None,
                    )
                    .send()
                    .promise
                    .await?;
                return Err(capnp::Error::failed(
                    "forbidden method unexpectedly succeeded".into(),
                ));
            }
            "exit" => {
                let mut state = self.0.borrow_mut();
                state.exit = true;
                if let Some(waiter) = state.waiter.take() {
                    waiter.wake();
                }
            }
            "trap" => {
                #[cfg(target_arch = "wasm32")]
                core::arch::wasm32::unreachable();
                #[cfg(not(target_arch = "wasm32"))]
                panic!("Gate2B requested guest trap");
            }
            _ => return Err(capnp::Error::failed("unknown Gate2B command".into())),
        }
        Ok(())
    }
}

async fn run_gate2b_sessions() -> Result<(), capnp::Error> {
    let state = Rc::new(std::cell::RefCell::new(Gate2bState::default()));
    let bootstrap: Membrane = capnp_rpc::new_client(Gate2bExports(state.clone()));
    let command: system_capnp::vat_client::Client =
        capnp_rpc::new_client(Gate2bCommands(state.clone()));
    state.borrow_mut().exports.push(NamedCap {
        name: "command".into(),
        cap: command.client,
    });
    system::serve(bootstrap.client, |membrane: Membrane| async move {
        let caps = read_extras(&membrane).await?;
        let peer = std::env::var("WW_GATE2B_PEER")
            .unwrap()
            .split(',')
            .map(|byte| byte.parse::<u8>().unwrap())
            .collect::<Vec<_>>();
        if let Some(raw) = caps.iter().find(|cap| cap.name == "raw-grant") {
            state.borrow_mut().exports.push(NamedCap {
                name: "raw-grant".into(),
                cap: raw.cap.clone(),
            });
            let dialer = system_capnp::stream_dialer::Client::new(raw.cap.clone().hook);
            let mut dial = dialer.dial_request();
            dial.get().set_peer(&peer);
            dial.get().set_protocol("gate2b-raw");
            let stream = dial.send().promise.await?.get()?.get_stream()?;
            state.borrow_mut().exports.push(NamedCap {
                name: "raw-stream".into(),
                cap: stream.client,
            });
        }
        if let Some(cap) = caps.iter().find(|cap| cap.name == "grant") {
            let grant = system_capnp::vat_client::Client::new(cap.cap.clone().hook);
            state.borrow_mut().grant = Some(grant.clone());
            state.borrow_mut().exports.push(NamedCap {
                name: "grant".into(),
                cap: grant.client,
            });
        }
        for name in ["grant", "independent"] {
            let Some(cap) = caps.iter().find(|cap| cap.name == name) else {
                continue;
            };
            let dialer = system_capnp::vat_client::Client::new(cap.cap.clone().hook);
            let mut dial = dialer.dial_request();
            dial.get().set_peer(&peer);
            dial.get().set_protocol("gate2b-sessions");
            let response = dial.send().promise.await?;
            let session: system_capnp::process::Client =
                response.get()?.get_cap().get_as_capability()?;
            session.stdin_request().send().promise.await?;
            let mut state = state.borrow_mut();
            let index = state.sessions.len();
            state.sessions.push(session.clone());
            state.exports.push(NamedCap {
                name: format!("session-{index}"),
                cap: session.client,
            });
        }
        emit(json!({"mode":"gate2b-sessions", "ready":true}));
        std::future::poll_fn(|cx| {
            let mut state = state.borrow_mut();
            if state.exit {
                std::task::Poll::Ready(())
            } else {
                state.waiter = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await;
        Ok(())
    })
    .await
}

#[cfg(feature = "gate2b-root")]
struct Gate2bRootPeer(Rc<std::cell::RefCell<Option<Vec<u8>>>>);

#[cfg(feature = "gate2b-root")]
impl routing_capnp::provider_sink::Server for Gate2bRootPeer {
    async fn provider(
        self: capnp::capability::Rc<Self>,
        params: routing_capnp::provider_sink::ProviderParams,
        _: routing_capnp::provider_sink::ProviderResults,
    ) -> capnp::Result<()> {
        *self.0.borrow_mut() = Some(params.get()?.get_info()?.get_peer_id()?.to_vec());
        Ok(())
    }

    async fn done(
        self: capnp::capability::Rc<Self>,
        _: routing_capnp::provider_sink::DoneParams,
        _: routing_capnp::provider_sink::DoneResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

#[cfg(feature = "gate2b-root")]
static ROOT_SESSION: std::sync::Mutex<Option<system::PreparedSession>> =
    std::sync::Mutex::new(None);

#[cfg(feature = "gate2b-root")]
async fn prepare_gate2b_root() -> capnp::Result<system::PreparedSession> {
    system::prepare_session(|membrane: Membrane| async move {
        let response = membrane.graft_request().send().promise.await?;
        let graft = response.get()?;
        let finder = graft.get_routing()?.get_finder()?;
        let raw = graft.get_network()?.get_stream().get_dialer()?;
        let vat = graft.get_network()?.get_vat().get_dialer()?;
        Ok(async move {
            let peer = Rc::new(std::cell::RefCell::new(None));
            let sink: routing_capnp::provider_sink::Client =
                capnp_rpc::new_client(Gate2bRootPeer(peer.clone()));
            let mut find = finder.find_providers_request();
            find.get().set_key(PROVIDER_KEY);
            find.get().set_count(1);
            find.get().set_sink(sink);
            find.send().promise.await?;
            let peer = peer
                .borrow()
                .clone()
                .ok_or_else(|| capnp::Error::failed("root test provider missing".into()))?;
            let mut dial = raw.dial_request();
            dial.get().set_peer(&peer);
            dial.get().set_protocol("gate2b-raw");
            let raw_stream = dial.send().promise.await?.get()?.get_stream()?;
            let mut dial = vat.dial_request();
            dial.get().set_peer(&peer);
            dial.get().set_protocol("gate2b-sessions");
            let response = dial.send().promise.await?;
            let session: system_capnp::process::Client =
                response.get()?.get_cap().get_as_capability()?;
            session.stdin_request().send().promise.await?;
            std::future::pending::<()>().await;
            drop((session, raw_stream));
            Ok(())
        })
    })
    .await
}

/// The second half of the upload stays in the guest until the upstream
/// acknowledges the prefix on a separate HTTP request.
struct ProbeUpload {
    sent: Cell<usize>,
    http: http_capnp::http_client::Client,
    ack_url: String,
}

#[allow(refining_impl_trait)]
impl http_capnp::request_body::Server for ProbeUpload {
    fn read(
        self: capnp::capability::Rc<Self>,
        params: http_capnp::request_body::ReadParams,
        mut results: http_capnp::request_body::ReadResults,
    ) -> Promise<(), capnp::Error> {
        let max_bytes = pry!(params.get()).get_max_bytes() as usize;
        Promise::from_future(async move {
            let start = self.sent.get();
            let prefix = b"prefix";
            let upload = b"prefix-suffix";
            if start == prefix.len() {
                let mut ack = self.http.get_request();
                ack.get().set_url(&self.ack_url);
                let ack = ack.send().promise.await?;
                if ack.get()?.get_status() != 204 {
                    return Err(capnp::Error::failed(
                        "upload prefix was not acknowledged".into(),
                    ));
                }
            }
            let limit = if start < prefix.len() {
                prefix.len()
            } else {
                upload.len()
            };
            let end = limit.min(start.saturating_add(max_bytes));
            results.get().set_data(&upload[start..end]);
            self.sent.set(end);
            Ok(())
        })
    }
}

async fn invoke_named(membrane: Membrane, requested: String) -> Value {
    let result: Result<Value, capnp::Error> = async {
        let response = membrane.graft_request().send().promise.await?;
        let graft = response.get()?;
        let caps = graft.get_extras()?;
        let mut extras = Vec::with_capacity(caps.len() as usize);
        for entry in caps.iter() {
            extras.push(NamedCap {
                name: entry
                    .get_name()?
                    .to_str()
                    .map_err(|error| capnp::Error::failed(error.to_string()))?
                    .to_owned(),
                cap: entry
                    .get_cap()
                    .get_as_capability::<capnp::capability::Client>()?,
            });
        }
        match requested.as_str() {
            "peer-id" => {
                if !graft.has_peer_id() {
                    return Err(capnp::Error::failed("peerId is withheld".into()));
                }
                Ok(json!({"peer_id": graft.get_peer_id()?.to_vec()}))
            }
            "stat" => {
                if !graft.has_stat() {
                    return Err(capnp::Error::failed("stat is withheld".into()));
                }
                let stat = graft.get_stat()?.snapshot_request().send().promise.await?;
                let stat = stat.get()?.get_stat()?;
                Ok(json!({
                    "listen_addrs": stat.get_listen_addrs()?.len(),
                    "connected_peer_count": stat.get_connected_peer_count(),
                }))
            }
            "runtime" => {
                if !graft.has_runtime() {
                    return Err(capnp::Error::failed("runtime is withheld".into()));
                }
                let runtime = graft.get_runtime()?;
                let mut load = runtime.load_request();
                load.get().set_wasm(&[]);
                let executor = load.send().promise.await?.get()?.get_executor()?;
                let bytecode_cid = executor
                    .bytecode_cid_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cid()?
                    .to_str()
                    .map_err(|error| capnp::Error::failed(error.to_string()))?
                    .to_owned();
                Ok(json!({"executor_obtained": true, "executor_bytecode_cid": bytecode_cid}))
            }
            "routing-finder" => {
                let routing = graft.get_routing()?;
                if !routing.has_finder() {
                    return Err(capnp::Error::failed("routing.finder is withheld".into()));
                }
                let finder = routing.get_finder()?;
                let (providers, done) = call_finder(&finder, 0).await?;
                Ok(json!({"providers": providers, "done": done}))
            }
            "routing-announcer" => {
                let routing = graft.get_routing()?;
                if !routing.has_announcer() {
                    return Err(capnp::Error::failed("routing.announcer is withheld".into()));
                }
                let announcer = routing.get_announcer()?;
                call_announcer(&announcer).await?;
                Ok(json!({"provide": true}))
            }
            "identity" => {
                if !graft.has_identity() {
                    return Err(capnp::Error::failed("identity is withheld".into()));
                }
                let identity = graft.get_identity()?;
                let mut signer = identity.signer_request();
                signer.get().set_domain("authority-probe");
                let signer = signer.send().promise.await?.get()?.get_signer()?;
                let mut sign = signer.sign_request();
                sign.get().set_nonce(7);
                sign.get().set_epoch_seq(1);
                let signature_len = sign.send().promise.await?.get()?.get_sig()?.len();
                Ok(json!({"signature_len": signature_len}))
            }
            "authority" => {
                if !graft.has_authority() {
                    return Err(capnp::Error::failed("authority is withheld".into()));
                }
                let authority = graft.get_authority()?;
                let session: auth_capnp::opaque_session::Client = find_cap(&extras, "session")?;
                let mut guard = authority.guard_request();
                guard.get().set_session(session);
                {
                    let mut policy = guard.get().get_policy()?;
                    let mut profiles = policy.reborrow().init_profiles(1);
                    let mut profile = profiles.reborrow().get(0);
                    profile.set_name("authority-probe");
                    let mut methods = profile.init_methods(1);
                    let mut method = methods.reborrow().get(0);
                    method.set_interface_id(0xdb52_c251_06bc_2c5e);
                    method.set_ordinal(0);
                    let mut recipients = policy.init_recipients(1);
                    let mut recipient = recipients.reborrow().get(0);
                    recipient.set_verifying_key(&[0xa5; 32]);
                    recipient.set_profile("authority-probe");
                }
                let terminal = guard.send().promise.await?.get()?.get_terminal()?;
                let _ = terminal;
                Ok(json!({
                    "guard_callable": true,
                    "terminal_obtained": true,
                }))
            }
            "stream-listener" => {
                let network = graft.get_network()?;
                if !network.get_stream().has_listener() {
                    return Err(capnp::Error::failed(
                        "network.stream.listener is withheld".into(),
                    ));
                }
                let listener = network.get_stream().get_listener()?;
                let executor: system_capnp::executor::Client = find_cap(&extras, "bound-executor")?;
                let mut request = listener.listen_request();
                request.get().set_executor(executor);
                request.get().set_protocol("authority-probe");
                request.get().set_membrane(membrane.clone());
                request.send().promise.await?;
                Ok(json!({"rpc_reached": true}))
            }
            "stream-dialer" => {
                let network = graft.get_network()?;
                if !network.get_stream().has_dialer() {
                    return Err(capnp::Error::failed(
                        "network.stream.dialer is withheld".into(),
                    ));
                }
                let dialer = network.get_stream().get_dialer()?;
                let mut request = dialer.dial_request();
                request.get().set_peer(b"authority-probe-peer");
                request.get().set_protocol("authority-probe");
                let stream = request.send().promise.await?.get()?.get_stream()?;
                let mut read = stream.read_request();
                read.get().set_max_bytes(1);
                let bytes = read.send().promise.await?.get()?.get_data()?.to_vec();
                Ok(json!({"rpc_reached": true, "read_bytes": bytes.len()}))
            }
            "vat-listener" => {
                let network = graft.get_network()?;
                if !network.get_vat().has_listener() {
                    return Err(capnp::Error::failed(
                        "network.vat.listener is withheld".into(),
                    ));
                }
                let listener = network.get_vat().get_listener()?;
                let executor: system_capnp::executor::Client = find_cap(&extras, "bound-executor")?;
                let mut request = listener.serve_raw_request();
                request
                    .get()
                    .init_cap()
                    .set_as_capability(executor.client.hook);
                request.get().set_protocol("authority-probe");
                request.send().promise.await?;
                Ok(json!({"rpc_reached": true}))
            }
            "vat-dialer" => {
                let network = graft.get_network()?;
                if !network.get_vat().has_dialer() {
                    return Err(capnp::Error::failed(
                        "network.vat.dialer is withheld".into(),
                    ));
                }
                let dialer = network.get_vat().get_dialer()?;
                let mut request = dialer.dial_request();
                request.get().set_peer(b"authority-probe-peer");
                request.get().set_protocol("authority-probe");
                let cap = request
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cap()
                    .get_as_capability::<capnp::capability::Client>()?;
                let executor = system_capnp::executor::Client::new(cap.hook);
                let bytecode_cid = executor
                    .bytecode_cid_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cid()?
                    .to_str()
                    .map_err(|error| capnp::Error::failed(error.to_string()))?
                    .to_owned();
                Ok(json!({"rpc_reached": true, "executor_bytecode_cid": bytecode_cid}))
            }
            "http-listener" => {
                let network = graft.get_network()?;
                if !network.get_http().has_listener() {
                    return Err(capnp::Error::failed(
                        "network.http.listener is withheld".into(),
                    ));
                }
                let listener = network.get_http().get_listener()?;
                let executor: system_capnp::executor::Client = find_cap(&extras, "bound-executor")?;
                let mut request = listener.listen_request();
                request.get().set_executor(executor);
                request.get().set_prefix("/authority-probe");
                request.get().set_membrane(membrane.clone());
                request.send().promise.await?;
                Ok(json!({"rpc_reached": true}))
            }
            "http-dialer" | "http-post" => {
                let network = graft.get_network()?;
                let http_group = network.get_http();
                if !http_group.has_dialer() {
                    return Err(capnp::Error::failed(
                        "network.http.dialer is withheld".into(),
                    ));
                }
                let http = http_group.get_dialer()?;
                let base = std::env::var("WW_PROBE_HTTP_URL")
                    .map_err(|error| capnp::Error::failed(error.to_string()))?;
                let url = format!("{base}/authority-probe");
                let (status, body) = if requested == "http-post" {
                    let mut request = http.post_request();
                    request.get().set_url(&url);
                    request.get().set_body(capnp_rpc::new_client(ProbeUpload {
                        sent: Cell::new(0),
                        http: http.clone(),
                        ack_url: format!("{base}/prefix-received"),
                    }));
                    let response = request.send().promise.await?;
                    (response.get()?.get_status(), response.get()?.get_body()?)
                } else {
                    let mut request = http.get_request();
                    request.get().set_url(&url);
                    let response = request.send().promise.await?;
                    (response.get()?.get_status(), response.get()?.get_body()?)
                };
                let mut read = body.read_request();
                read.get().set_max_bytes(1);
                let first = read.send().promise.await?;
                Ok(json!({
                    "rpc_reached": true,
                    "status": status,
                    "first_chunk": first.get()?.get_data()?,
                }))
            }
            other => {
                let runtime: system_capnp::runtime::Client = find_cap(&extras, other)?;
                let mut load = runtime.load_request();
                load.get().set_wasm(&[]);
                let executor = load.send().promise.await?.get()?.get_executor()?;
                let bytecode_cid = executor
                    .bytecode_cid_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cid()?
                    .to_str()
                    .map_err(|error| capnp::Error::failed(error.to_string()))?
                    .to_owned();
                Ok(json!({"bytecode_cid": bytecode_cid}))
            }
        }
    }
    .await;

    match result {
        Ok(detail) => json!({"mode": "invoke", "name": requested, "ok": true, "detail": detail}),
        Err(error) => {
            json!({"mode": "invoke", "name": requested, "ok": false, "error": text_error(error)})
        }
    }
}

async fn run_invoke() -> Result<(), capnp::Error> {
    let requested = std::env::var("WW_PROBE_CAP").unwrap_or_else(|_| "peer-id".to_owned());
    system::run(|membrane: Membrane| async move {
        emit(invoke_named(membrane, requested).await);
        Ok(())
    })
    .await
}

async fn run_arbitrary_name() -> Result<(), capnp::Error> {
    let requested =
        std::env::var("WW_PROBE_NAME").unwrap_or_else(|_| "definitely-not-granted".to_owned());
    system::run(|membrane: Membrane| async move {
        let value = match read_extras(&membrane).await {
            Ok(caps) => {
                let matching: Vec<_> = caps
                    .iter()
                    .filter(|entry| entry.name == requested)
                    .map(|entry| entry.name.clone())
                    .collect();
                json!({
                    "mode": "arbitrary-name",
                    "name": requested,
                    "resolved": !matching.is_empty(),
                    "matches": matching,
                })
            }
            Err(error) => json!({
                "mode": "arbitrary-name",
                "name": requested,
                "resolved": false,
                "error": text_error(error),
            }),
        };
        emit(value);
        Ok(())
    })
    .await
}

async fn run_alias_redelivery() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let deliveries = [
                read_extras(&membrane).await?,
                read_extras(&membrane).await?,
            ];
            let mut observed = Vec::new();
            for (delivery, caps) in deliveries.iter().enumerate() {
                for name in ["alias-a", "alias-b"] {
                    let runtime: system_capnp::runtime::Client = find_cap(caps, name)?;
                    let mut load = runtime.load_request();
                    load.get().set_wasm(&[]);
                    let executor = load.send().promise.await?.get()?.get_executor()?;
                    let response = executor.bytecode_cid_request().send().promise.await?;
                    observed.push(json!({
                        "delivery": delivery + 1,
                        "name": name,
                        "bytecode_cid": response.get()?.get_cid()?.to_str().map_err(|error| capnp::Error::failed(error.to_string()))?,
                    }));
                }
            }
            Ok(json!({"observed": observed}))
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": "alias-redelivery", "ok": true, "detail": detail}),
            Err(error) => {
                json!({"mode": "alias-redelivery", "ok": false, "error": text_error(error)})
            }
        });
        Ok(())
    })
    .await
}

async fn run_attenuated() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let response = membrane.graft_request().send().promise.await?;
            let graft = response.get()?;
            if !graft.has_runtime() {
                return Err(capnp::Error::failed("runtime is withheld".into()));
            }
            let runtime = graft.get_runtime()?;
            let mut load = runtime.load_request();
            load.get().set_wasm(&[]);
            let executor = load.send().promise.await?.get()?.get_executor()?;
            let bytecode_cid_denied = match executor.bytecode_cid_request().send().promise.await {
                Ok(_) => {
                    return Err(capnp::Error::failed(
                        "recursively attenuated Executor unexpectedly allowed bytecodeCid".into(),
                    ))
                }
                Err(error) => error,
            };
            Ok(json!({
                "extras": names(&read_extras(&membrane).await?),
                "executor_returned": true,
                "bytecode_cid_denied": bytecode_cid_denied.to_string(),
            }))
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": "attenuated", "ok": true, "detail": detail}),
            Err(error) => json!({"mode": "attenuated", "ok": false, "error": text_error(error)}),
        });
        Ok(())
    })
    .await
}

async fn run_trusted_lattice() -> Result<(), capnp::Error> {
    let image = std::env::var("WW_PROBE_IMAGE")
        .unwrap_or_else(|_| "runtime-selected-image".to_owned())
        .into_bytes();
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let response = membrane.graft_request().send().promise.await?;
            let graft = response.get()?;
            if !graft.has_runtime() {
                return Err(capnp::Error::failed("runtime is withheld".into()));
            }
            let caps = read_extras(&membrane).await?;
            let runtime = graft.get_runtime()?;
            let bound: system_capnp::executor::Client = find_cap(&caps, "bound-executor")?;

            let mut load = runtime.load_request();
            load.get().set_wasm(&image);
            let selected = load.send().promise.await?.get()?.get_executor()?;
            let selected_bytecode_cid = selected
                .bytecode_cid_request()
                .send()
                .promise
                .await?
                .get()?
                .get_cid()?
                .to_str()
                .map_err(|error| capnp::Error::failed(error.to_string()))?
                .to_owned();
            let bound_bytecode_cid = bound
                .bytecode_cid_request()
                .send()
                .promise
                .await?
                .get()?
                .get_cid()?
                .to_str()
                .map_err(|error| capnp::Error::failed(error.to_string()))?
                .to_owned();
            Ok(json!({
                "extras": names(&caps),
                "runtime": true,
                "selected_bytecode_cid": selected_bytecode_cid,
                "bound_bytecode_cid": bound_bytecode_cid,
                "different_bytecode": selected_bytecode_cid != bound_bytecode_cid,
            }))
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": "trusted-lattice", "ok": true, "detail": detail}),
            Err(error) => {
                json!({"mode": "trusted-lattice", "ok": false, "error": text_error(error)})
            }
        });
        Ok(())
    })
    .await
}

async fn run_epoch_http_listen() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<(), capnp::Error> = async {
            let response = membrane.graft_request().send().promise.await?;
            let graft = response.get()?;
            let caps = graft.get_extras()?;
            let mut extras = Vec::with_capacity(caps.len() as usize);
            for entry in caps.iter() {
                extras.push(NamedCap {
                    name: entry
                        .get_name()?
                        .to_str()
                        .map_err(|error| capnp::Error::failed(error.to_string()))?
                        .to_owned(),
                    cap: entry
                        .get_cap()
                        .get_as_capability::<capnp::capability::Client>()?,
                });
            }
            let executor: system_capnp::executor::Client = find_cap(&extras, "bound-executor")?;
            let network = graft.get_network()?;
            let http = network.get_http();
            if !http.has_listener() {
                return Err(capnp::Error::failed(
                    "network.http.listener is withheld".into(),
                ));
            }
            let listener = http.get_listener()?;
            let mut listen = listener.listen_request();
            listen.get().set_executor(executor);
            listen.get().set_prefix("/epoch-probe");
            listen.get().set_membrane(membrane.clone());
            listen.send().promise.await?;
            Ok(())
        }
        .await;

        emit(match result {
            Ok(()) => json!({"mode": "epoch-http-listen", "ok": true}),
            Err(error) => json!({
                "mode": "epoch-http-listen",
                "ok": false,
                "error": text_error(error),
            }),
        });
        Ok(())
    })
    .await
}

async fn run_late_delegation() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let initial = read_extras(&membrane).await?;
            let initial_names = names(&initial);
            let vat_client: system_capnp::vat_client::Client = find_cap(&initial, "mailbox")?;
            let mut receive = vat_client.dial_request();
            receive.get().set_peer(&[]);
            receive.get().set_protocol("late-delegation");
            let delegated = receive
                .send()
                .promise
                .await?
                .get()?
                .get_cap()
                .get_as_capability::<AnyClient>()?;
            let delegated = system_capnp::runtime::Client::new(delegated.hook);
            let mut load = delegated.load_request();
            load.get().set_wasm(&[]);
            let executor = load.send().promise.await?.get()?.get_executor()?;
            let bytecode_cid = executor
                .bytecode_cid_request()
                .send()
                .promise
                .await?
                .get()?
                .get_cid()?
                .to_str()
                .map_err(|error| capnp::Error::failed(error.to_string()))?
                .to_owned();
            let after_names = names(&read_extras(&membrane).await?);
            Ok(json!({
                "initial_names": initial_names,
                "received_later": ["delegated-x"],
                "current_holdings": ["mailbox", "delegated-x"],
                "after_names": after_names,
                "delegated_bytecode_cid": bytecode_cid,
            }))
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": "late-delegation", "ok": true, "detail": detail}),
            Err(error) => {
                json!({"mode": "late-delegation", "ok": false, "error": text_error(error)})
            }
        });
        Ok(())
    })
    .await
}

async fn run_invoke_all() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let mut results = Vec::new();
        let mut usable = Vec::new();
        for name in [
            "peer-id",
            "stat",
            "stream-listener",
            "stream-dialer",
            "vat-listener",
            "vat-dialer",
            "http-listener",
            "http-dialer",
            "runtime",
            "routing-finder",
            "routing-announcer",
            "authority",
            "identity",
        ] {
            let result = invoke_named(membrane.clone(), name.to_owned()).await;
            if result["ok"] == true {
                usable.push(name);
            }
            results.push(result);
        }
        emit(json!({
            "mode": "invoke-all",
            "usable": usable,
            "results": results,
        }));
        Ok(())
    })
    .await
}

struct ProviderSink {
    providers: Rc<Cell<u32>>,
    done: Rc<Cell<bool>>,
}

#[allow(refining_impl_trait)]
impl routing_capnp::provider_sink::Server for ProviderSink {
    fn provider(
        self: Rc<Self>,
        _params: routing_capnp::provider_sink::ProviderParams,
        _results: routing_capnp::provider_sink::ProviderResults,
    ) -> Promise<(), capnp::Error> {
        self.providers.set(self.providers.get() + 1);
        Promise::ok(())
    }

    fn done(
        self: Rc<Self>,
        _params: routing_capnp::provider_sink::DoneParams,
        _results: routing_capnp::provider_sink::DoneResults,
    ) -> Promise<(), capnp::Error> {
        self.done.set(true);
        Promise::ok(())
    }
}

async fn call_finder(
    finder: &routing_capnp::finder::Client,
    count: u32,
) -> Result<(u32, bool), capnp::Error> {
    let providers = Rc::new(Cell::new(0));
    let done = Rc::new(Cell::new(false));
    let sink: routing_capnp::provider_sink::Client = capnp_rpc::new_client(ProviderSink {
        providers: providers.clone(),
        done: done.clone(),
    });
    let mut find = finder.find_providers_request();
    find.get().set_key(PROVIDER_KEY);
    find.get().set_count(count);
    find.get().set_sink(sink);
    find.send().promise.await?;
    Ok((providers.get(), done.get()))
}

async fn call_announcer(announcer: &routing_capnp::announcer::Client) -> Result<(), capnp::Error> {
    let mut provide = announcer.provide_request();
    provide.get().set_key(PROVIDER_KEY);
    provide.send().promise.await.map(|_| ())
}

async fn run_provider_routing(mode: &'static str) -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let response = membrane.graft_request().send().promise.await?;
            let graft = response.get()?;
            let routing = graft.get_routing()?;
            match mode {
                "routing-finder" => {
                    if !routing.has_finder() {
                        return Err(capnp::Error::failed("routing.finder is withheld".into()));
                    }
                    let finder = routing.get_finder()?;
                    let (providers, done) = call_finder(&finder, 3).await?;
                    Ok(json!({
                        "find_providers": true,
                        "providers": providers,
                        "done": done,
                        "announcer_withheld": !routing.has_announcer(),
                    }))
                }
                "routing-announcer" => {
                    if !routing.has_announcer() {
                        return Err(capnp::Error::failed("routing.announcer is withheld".into()));
                    }
                    let announcer = routing.get_announcer()?;
                    call_announcer(&announcer).await?;
                    Ok(json!({
                        "provide": true,
                        "finder_withheld": !routing.has_finder(),
                    }))
                }
                "routing-both" => {
                    if !routing.has_finder() || !routing.has_announcer() {
                        return Err(capnp::Error::failed(
                            "routing finder or announcer is withheld".into(),
                        ));
                    }
                    let finder = routing.get_finder()?;
                    let announcer = routing.get_announcer()?;
                    call_announcer(&announcer).await?;
                    let (providers, done) = call_finder(&finder, 3).await?;
                    Ok(json!({
                        "provide": true,
                        "find_providers": true,
                        "providers": providers,
                        "done": done,
                        "typed_fields": ["finder", "announcer"],
                    }))
                }
                _ => Err(capnp::Error::failed(format!(
                    "unknown provider-routing probe mode: {mode}"
                ))),
            }
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": mode, "ok": true, "detail": detail}),
            Err(error) => json!({"mode": mode, "ok": false, "error": text_error(error)}),
        });
        Ok(())
    })
    .await
}

async fn read_all(stream: system_capnp::byte_stream::Client) -> Result<Vec<u8>, capnp::Error> {
    let mut output = Vec::new();
    loop {
        let mut request = stream.read_request();
        request.get().set_max_bytes(64 * 1024);
        let response = request.send().promise.await?;
        let bytes = response.get()?.get_data()?;
        if bytes.is_empty() {
            return Ok(output);
        }
        output.extend_from_slice(bytes);
    }
}

async fn run_descendant() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let caps = read_extras(&membrane).await?;
            let executor: system_capnp::executor::Client = find_cap(&caps, "restricted-executor")?;
            let narrow = caps.iter().find(|entry| entry.name == "narrow");

            let mut alias_request = executor.spawn_request();
            {
                let mut args = alias_request.get().init_args(2);
                args.set(0, "authority-probe");
                args.set(1, "alias-redelivery");
            }
            alias_request.get().init_env(0);
            let aliases = narrow
                .map(|narrow| {
                    ["alias-a", "alias-b"]
                        .into_iter()
                        .map(|name| NamedCap {
                            name: name.to_owned(),
                            cap: narrow.cap.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            alias_request.get().set_membrane(extras_membrane(aliases));
            let alias_process = alias_request.send().promise.await?.get()?.get_process()?;
            let alias_stdout = alias_process
                .stdout_request()
                .send()
                .promise
                .await?
                .get()?
                .get_stream()?;
            let alias_output = read_all(alias_stdout).await?;
            let alias_text = String::from_utf8(alias_output)
                .map_err(|error| capnp::Error::failed(error.to_string()))?;
            let aliases: Value = serde_json::from_str(alias_text.trim())
                .map_err(|error| capnp::Error::failed(error.to_string()))?;

            let mut omitted_request = executor.spawn_request();
            {
                let mut args = omitted_request.get().init_args(2);
                args.set(0, "authority-probe");
                args.set(1, "inspect-authority");
            }
            omitted_request.get().init_env(0);
            omitted_request
                .get()
                .set_membrane(extras_membrane(Vec::new()));
            let omitted_process = omitted_request.send().promise.await?.get()?.get_process()?;
            let omitted_stdout = omitted_process
                .stdout_request()
                .send()
                .promise
                .await?
                .get()?
                .get_stream()?;
            let omitted_output = read_all(omitted_stdout).await?;
            let omitted_text = String::from_utf8(omitted_output)
                .map_err(|error| capnp::Error::failed(error.to_string()))?;
            let omitted: Value = serde_json::from_str(omitted_text.trim())
                .map_err(|error| capnp::Error::failed(error.to_string()))?;
            Ok(json!({
                "parent_names": names(&caps),
                "aliases": aliases,
                "omitted": omitted,
            }))
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": "descendant", "ok": true, "detail": detail}),
            Err(error) => json!({"mode": "descendant", "ok": false, "error": text_error(error)}),
        });
        Ok(())
    })
    .await
}

async fn run_raw_runtime() -> Result<(), capnp::Error> {
    system::run(|runtime: system_capnp::runtime::Client| async move {
        let mut load = runtime.load_request();
        load.get().set_wasm(&[]);
        let result = load.send().promise.await;
        emit(match result {
            Ok(_) => json!({"mode": "raw-runtime", "ok": true}),
            Err(error) => json!({"mode": "raw-runtime", "ok": false, "error": text_error(error)}),
        });
        Ok(())
    })
    .await
}

async fn run_substrate() -> Result<(), capnp::Error> {
    system::run(|_membrane: Membrane| async move {
        let args: Vec<String> = std::env::args().collect();
        let env: Vec<(String, String)> = std::env::vars().collect();
        let root = std::fs::read_dir("/").map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        });
        let cid_path = std::env::var("WW_PROBE_KNOWN_CID_PATH").ok();
        let known_cid_read = cid_path
            .as_deref()
            .map(std::fs::read)
            .map(|result| result.map(|bytes| bytes.len()).map_err(text_error));
        let cid_enumeration = std::fs::read_dir("/ipfs").map(|entries| entries.count());
        let ipfs_mutation = cid_path
            .as_deref()
            .map(|path| std::fs::write(path, b"authority-probe").map_err(text_error));
        let scratch_path = format!("/tmp/authority-probe-{}", random_u64());
        let scratch = std::fs::write(&scratch_path, b"scratch")
            .and_then(|_| std::fs::read(&scratch_path))
            .map(|bytes| bytes == b"scratch")
            .map_err(text_error);

        emit(json!({
            "mode": "substrate",
            "args": args,
            "env": env,
            "stdio": {
                "stdin_terminal": std::io::stdin().is_terminal(),
                "stdout_terminal": std::io::stdout().is_terminal(),
                "stderr_terminal": std::io::stderr().is_terminal(),
            },
            "filesystem": {
                "root_entries": value_or_error(root),
                "known_cid_path": cid_path,
                "known_cid_read": optional_result(known_cid_read),
                "cid_enumeration": value_or_error(cid_enumeration),
                "ipfs_mutation": optional_result(ipfs_mutation),
                "scratch": value_or_error(scratch),
            },
            "clock": {
                "wall_unix_nanos": std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default()
                    .to_string(),
                "monotonic_nanos": monotonic_now(),
            },
            "random_u64": random_u64(),
        }));
        Ok(())
    })
    .await
}

async fn run_scratch_observe() -> Result<(), capnp::Error> {
    system::run(|_membrane: Membrane| async move {
        let path = "/tmp/authority-probe-private";
        let observed_before_write = std::path::Path::new(path).exists();
        let write = std::fs::write(path, b"sibling").map_err(text_error);
        emit(json!({
            "mode": "scratch-observe",
            "observed_before_write": observed_before_write,
            "write": value_or_error(write),
        }));
        Ok(())
    })
    .await
}

async fn run_scratch_parent() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let caps = read_extras(&membrane).await?;
            let executor: system_capnp::executor::Client = find_cap(&caps, "restricted-executor")?;
            let path = "/tmp/authority-probe-private";
            std::fs::write(path, b"parent")
                .map_err(|error| capnp::Error::failed(error.to_string()))?;

            let mut spawn = executor.spawn_request();
            {
                let mut args = spawn.get().init_args(2);
                args.set(0, "authority-probe");
                args.set(1, "scratch-observe");
            }
            spawn.get().init_env(0);
            spawn.get().set_membrane(extras_membrane(Vec::new()));
            let child = spawn.send().promise.await?.get()?.get_process()?;
            let stdout = child
                .stdout_request()
                .send()
                .promise
                .await?
                .get()?
                .get_stream()?;
            let output = read_all(stdout).await?;
            let child_report: Value = serde_json::from_slice(&output)
                .map_err(|error| capnp::Error::failed(error.to_string()))?;
            let parent_after =
                std::fs::read(path).map_err(|error| capnp::Error::failed(error.to_string()))?;

            Ok(json!({
                "parent_names": names(&caps),
                "child": child_report,
                "parent_after": parent_after,
            }))
        }
        .await;
        emit(match result {
            Ok(detail) => json!({"mode": "scratch-parent", "ok": true, "detail": detail}),
            Err(error) => {
                json!({"mode": "scratch-parent", "ok": false, "error": text_error(error)})
            }
        });
        Ok(())
    })
    .await
}

async fn run_no_graft() -> Result<(), capnp::Error> {
    system::run(|_membrane: Membrane| async move {
        emit(json!({"mode": "no-graft", "ok": true}));
        Ok(())
    })
    .await
}

async fn run_stateful_graft() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let mut peer_ids = Vec::new();
        for _ in 0..2 {
            let response = membrane.graft_request().send().promise.await?;
            let graft = response.get()?;
            if !graft.has_peer_id() {
                return Err(capnp::Error::failed("peerId is missing".into()));
            }
            peer_ids.push(graft.get_peer_id()?.to_vec());
        }
        emit(json!({
            "mode": "stateful-graft",
            "ok": true,
            "peer_ids": peer_ids,
        }));
        Ok(())
    })
    .await
}

async fn run_recipient_revoked_spawn() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let result: Result<Value, capnp::Error> = async {
            let caps = read_extras(&membrane).await?;
            let executor: system_capnp::executor::Client = find_cap(&caps, "bound-executor")?;
            let gate: system_capnp::runtime::Client = find_cap(&caps, "request-gate")?;
            let child_gate = caps
                .iter()
                .find(|entry| entry.name == "child-gate")
                .ok_or_else(|| capnp::Error::failed("capability 'child-gate' not found".into()))?;

            let mut first = executor.spawn_request();
            {
                let mut args = first.get().init_args(2);
                args.set(0, "authority-probe");
                args.set(1, "recipient-held-child");
            }
            first.get().init_env(0);
            first.get().set_membrane(extras_membrane(vec![NamedCap {
                name: "child-gate".into(),
                cap: child_gate.cap.clone(),
            }]));
            let first_process = first.send().promise.await?.get()?.get_process()?;

            let mut second = executor.spawn_request();
            second.get().init_args(0);
            second.get().init_env(0);
            second.get().set_membrane(extras_membrane(Vec::new()));

            let mut ready = gate.load_request();
            ready.get().set_wasm(&[]);
            ready.send().promise.await?;

            let second = second.send().promise.await;
            let (second_spawn, error) = match second {
                Ok(_) => (true, Value::Null),
                Err(error) => (false, Value::String(text_error(error))),
            };

            let mut observed = gate.load_request();
            observed.get().set_wasm(&[]);
            observed.send().promise.await?;

            drop(first_process);
            Ok(json!({
                "mode": "recipient-revoked-spawn",
                "first_spawn": true,
                "second_spawn": second_spawn,
                "error": error,
            }))
        }
        .await;
        emit(match result {
            Ok(report) => report,
            Err(error) => json!({
                "mode": "recipient-revoked-spawn",
                "first_spawn": false,
                "second_spawn": false,
                "error": text_error(error),
            }),
        });
        Ok(())
    })
    .await
}

async fn run_recipient_held_child() -> Result<(), capnp::Error> {
    system::run(|membrane: Membrane| async move {
        let caps = read_extras(&membrane).await?;
        let gate: system_capnp::runtime::Client = find_cap(&caps, "child-gate")?;
        let mut started = gate.load_request();
        started.get().set_wasm(&[]);
        started.send().promise.await?;
        Ok(())
    })
    .await
}

struct AuthorityProbe;

impl Guest for AuthorityProbe {
    async fn run() -> Result<(), ()> {
        let result = match std::env::args().nth(1).as_deref() {
            Some("enumerate") => run_enumerate().await,
            Some("invoke") => run_invoke().await,
            Some("arbitrary-name") => run_arbitrary_name().await,
            Some("alias-redelivery") => run_alias_redelivery().await,
            Some("attenuated") => run_attenuated().await,
            Some("trusted-lattice") => run_trusted_lattice().await,
            Some("epoch-http-listen") => run_epoch_http_listen().await,
            Some("late-delegation") => run_late_delegation().await,
            Some("invoke-all") => run_invoke_all().await,
            Some("inspect-authority") => run_inspect_authority().await,
            Some("routing-finder") => run_provider_routing("routing-finder").await,
            Some("routing-announcer") => run_provider_routing("routing-announcer").await,
            Some("routing-both") => run_provider_routing("routing-both").await,
            Some("descendant") => run_descendant().await,
            Some("raw-runtime") => run_raw_runtime().await,
            Some("cid-open") => {
                use std::io::Read as _;
                let path = std::env::var("WW_PROBE_KNOWN_CID_PATH").expect("CID path");
                match std::fs::File::open(path) {
                    Ok(mut file) => {
                        let mut content = String::new();
                        file.read_to_string(&mut content).expect("fixture text");
                        emit(json!({"opened": true, "content": content}));
                    }
                    Err(error) => emit(json!({"opened": false, "error": error.to_string()})),
                }
                Ok(())
            }
            Some("substrate") => run_substrate().await,
            Some("scratch-observe") => run_scratch_observe().await,
            Some("scratch-parent") => run_scratch_parent().await,
            Some("reentrant-callback") => run_reentrant_callback().await,
            Some("gate2b-sessions") => run_gate2b_sessions().await,
            Some("no-graft") => run_no_graft().await,
            Some("stateful-graft") => run_stateful_graft().await,
            Some("recipient-revoked-spawn") => run_recipient_revoked_spawn().await,
            Some("recipient-held-child") => run_recipient_held_child().await,
            _ => {
                #[cfg(feature = "gate2b-root")]
                {
                    let session = ROOT_SESSION
                        .lock()
                        .unwrap()
                        .take()
                        .expect("initialized root session");
                    session.run().await
                }
                #[cfg(not(feature = "gate2b-root"))]
                {
                    run_enumerate().await
                }
            }
        };
        result.map_err(|error| {
            eprintln!("authority probe RPC failed: {error}");
        })
    }
}

#[cfg(all(target_arch = "wasm32", feature = "gate2b-root"))]
impl gate2b_root_runtime::exports::wetware::kernel_runtime::boot::Guest for AuthorityProbe {
    async fn initialize(
    ) -> Result<(), gate2b_root_runtime::exports::wetware::kernel_runtime::boot::BootError> {
        let session = prepare_gate2b_root().await.map_err(|error| {
            gate2b_root_runtime::exports::wetware::kernel_runtime::boot::BootError {
                code: 1,
                message: error.to_string(),
            }
        })?;
        *ROOT_SESSION.lock().unwrap() = Some(session);
        Ok(())
    }
}

#[cfg(all(target_arch = "wasm32", feature = "gate2b-root"))]
gate2b_root_runtime::export!(AuthorityProbe with_types_in gate2b_root_runtime);

system::export!(AuthorityProbe);

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::traits::{Imbue, ImbueMut};

    struct LeakedStreamListener;

    #[allow(refining_impl_trait)]
    impl system_capnp::stream_listener::Server for LeakedStreamListener {
        fn listen(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::stream_listener::ListenParams,
            _results: system_capnp::stream_listener::ListenResults,
        ) -> Promise<(), capnp::Error> {
            Promise::ok(())
        }
    }

    #[test]
    fn withheld_authority_is_reported_from_null_typed_pointers() {
        let mut message = capnp::message::Builder::new_default();
        {
            let mut graft =
                message.init_root::<system_capnp::membrane::graft_results::Builder<'_>>();
            graft.set_peer_id(b"test-peer");
            graft.init_extras(0);
        }
        let graft = message
            .get_root_as_reader::<system_capnp::membrane::graft_results::Reader<'_>>()
            .expect("graft reader");

        assert_eq!(
            authority_presence(graft).expect("inspect typed graft pointers"),
            json!({
                "stat": false,
                "network": {
                    "stream": {"listener": false, "dialer": false},
                    "vat": {"listener": false, "dialer": false},
                    "http": {"listener": false, "dialer": false},
                },
                "routing": {"finder": false, "announcer": false},
                "runtime": false,
                "authority": false,
                "identity": false,
            })
        );
    }

    #[test]
    fn listener_presence_is_detected_without_bound_executor_extra() {
        let listener: system_capnp::stream_listener::Client =
            capnp_rpc::new_client(LeakedStreamListener);
        let mut message = capnp::message::Builder::new_default();
        let mut cap_table = Vec::new();
        {
            let mut graft =
                message.init_root::<system_capnp::membrane::graft_results::Builder<'_>>();
            graft.imbue_mut(&mut cap_table);
            graft.set_peer_id(b"test-peer");
            graft
                .reborrow()
                .init_network()
                .init_stream()
                .set_listener(listener);
            graft.init_extras(0);
        }
        let mut graft = message
            .get_root_as_reader::<system_capnp::membrane::graft_results::Reader<'_>>()
            .expect("graft reader");
        graft.imbue(&cap_table);

        assert_eq!(
            graft.get_extras().expect("extras").len(),
            0,
            "the leaked listener fixture must omit bound-executor"
        );
        let presence = authority_presence(graft).expect("inspect typed graft pointers");
        assert_eq!(presence["network"]["stream"]["listener"], true);
    }
}
