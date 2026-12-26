//! In-memory Topic tests with ordinary P3 Cells.
mod confinement;
mod controls;
mod datagram;
mod pressure;
mod production;
use capnp::{capability::Client, traits::Owned};
use futures::FutureExt;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use tokio::sync::{watch, Barrier};
use topic_probe::topic_capnp::{consumer, frame, payload, publisher, subscriber, subscription};
use ww::system_capnp::{executor, membrane, process};

struct Slot<T: Owned> {
    consumer: RefCell<Option<consumer::Client<T>>>,
    cancel_calls: Rc<Cell<usize>>,
}

impl<T: Owned> Slot<T> {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            consumer: RefCell::new(None),
            cancel_calls: Rc::default(),
        })
    }
}

impl<T: Owned + 'static> subscriber::Server<T> for Slot<T> {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<T>,
        mut results: subscriber::SubscribeResults<T>,
    ) -> capnp::Result<()> {
        let callback = params.get()?.get_consumer()?;
        let mut slot = self.consumer.borrow_mut();
        if slot.is_some() {
            return Err(capnp::Error::overloaded(
                "subscriber already registered".into(),
            ));
        }
        *slot = Some(callback);
        drop(slot);
        let handle: subscription::Client = capnp_rpc::new_client(Cancel {
            calls: self.cancel_calls.clone(),
            slot: RefCell::new(Some(self)),
        });
        // The parent grant can include publish and subscribe. The handle
        // itself only needs cancel, even under a combined grant.
        let policy = enforcement::MethodProfile::new()
            .allow_method(subscription::Client::cancel_request)
            .unwrap()
            .build();
        results
            .get()
            .set_subscription(enforcement::membrane_with_guarded_handoff(
                handle,
                Rc::new(policy),
            ));
        Ok(())
    }
}

struct Cancel<T: Owned> {
    calls: Rc<Cell<usize>>,
    slot: RefCell<Option<Rc<Slot<T>>>>,
}

impl<T: Owned + 'static> subscription::Server for Cancel<T> {
    async fn cancel(
        self: Rc<Self>,
        _: subscription::CancelParams,
        _: subscription::CancelResults,
    ) -> capnp::Result<()> {
        self.calls.update(|n| n + 1);
        if let Some(slot) = self.slot.take() {
            slot.consumer.take();
        }
        Ok(())
    }
}

struct Topic {
    payload: Rc<Slot<payload::Owned>>,
    frame: Rc<Slot<frame::Owned>>,
    registered: tokio::sync::Notify,
    subscriptions: Cell<usize>,
    names: Cell<usize>,
    // Record the actual target set before each dispatch.
    trace: RefCell<Vec<(Vec<u8>, bool, bool)>>,
}

impl Topic {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            payload: Slot::new(),
            frame: Slot::new(),
            registered: tokio::sync::Notify::new(),
            subscriptions: Cell::new(0),
            names: Cell::new(0),
            trace: RefCell::default(),
        })
    }
}

impl publisher::Server for Topic {
    async fn publish(self: Rc<Self>, params: publisher::PublishParams) -> capnp::Result<()> {
        let bytes = params.get()?.get_msg()?;
        let payload = self.payload.consumer.borrow().clone();
        let frame = self.frame.consumer.borrow().clone();
        let sequence = self.trace.borrow().len() as u64;
        self.trace
            .borrow_mut()
            .push((bytes.to_vec(), payload.is_some(), frame.is_some()));
        if let Some(client) = payload {
            let mut call = client.consume_request();
            call.get().init_msg().set_data(bytes);
            call.send().await?;
        }
        if let Some(client) = frame {
            let mut call = client.consume_request();
            let mut msg = call.get().init_msg();
            msg.set_sequence(sequence);
            msg.set_data(bytes);
            call.send().await?;
        }
        Ok(())
    }
}

// These barriers belong to the test harness. Every graft returns the same
// single capability. No control or reply capability travels in a message.
struct Gates {
    ready: Barrier,
    payload_cancelled: Barrier,
    finished: Barrier,
}

struct Grant {
    role: &'static str,
    cap: Client,
    gates: Rc<Gates>,
    calls: Cell<u8>,
}

impl membrane::Server for Grant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let call = self.calls.get();
        self.calls.set(call + 1);
        match (self.role, call) {
            ("payload" | "frame", 0) => {}
            ("publisher", 0) | ("payload" | "frame", 1) => {
                self.gates.ready.wait().await;
            }
            ("publisher", 1) => {
                self.gates.payload_cancelled.wait().await;
            }
            ("payload", 2) => {
                self.gates.payload_cancelled.wait().await;
                self.gates.finished.wait().await;
            }
            ("frame" | "publisher", 2) => {
                self.gates.finished.wait().await;
            }
            _ => {
                return Err(capnp::Error::failed(format!(
                    "unexpected {} graft {call}",
                    self.role
                )))
            }
        }
        let mut grant = results.get();
        grant.set_peer_id(b"topic-probe");
        let mut extra = grant.init_extras(1).get(0);
        extra.set_name("topic");
        extra.init_cap().set_as_capability(self.cap.clone().hook);
        Ok(())
    }
}

async fn spawn(
    executor: &executor::Client,
    gates: &Rc<Gates>,
    role: &'static str,
    cap: Client,
) -> capnp::Result<process::Client> {
    spawn_cell(
        executor,
        role,
        capnp_rpc::new_client(Grant {
            role,
            cap,
            gates: gates.clone(),
            calls: Cell::new(0),
        }),
    )
    .await
}

async fn spawn_cell(
    executor: &executor::Client,
    role: &str,
    grant: membrane::Client,
) -> capnp::Result<process::Client> {
    let mut request = executor.spawn_request();
    let mut args = request.get().init_args(2);
    args.set(0, "topic-probe");
    args.set(1, role);
    request.get().set_membrane(grant);
    request.send().promise.await?.get()?.get_process()
}

async fn check_exit(role: &str, process: &process::Client) -> capnp::Result<()> {
    let wait = process.wait_request().send().promise.await?;
    assert_eq!(wait.get()?.get_exit_code(), 0, "{role} Cell failed");
    Ok(())
}

async fn check_wasm(
    artifact_env: &str,
    test: impl AsyncFnOnce(executor::Client) -> capnp::Result<()>,
) {
    let artifact = std::env::var_os(artifact_env)
        .expect("run make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout");
    let wasm = std::fs::read(artifact).expect("read validated P3 component");
    let (owner, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )
    .unwrap();
    let (_shutdown, rx) = watch::channel(());
    let pool = ww::services::ExecutorPool::new(1, rx, resources.clone());
    // Drop the LocalSet and its RPC tasks before joining the pool, including
    // on load failure, timeout or a failed assertion in a Cell probe.
    let exercise = async {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let runtime = ww::launcher::create_runtime_client(
                    false,
                    authority::EpochGuard::fixed(authority::Epoch::zero()),
                    pool.runtime_engine(),
                    None,
                    ww::rpc::CachePolicy::Isolated,
                    resources,
                );
                let mut load = runtime.load_request();
                load.get().init_executable().set_bytecode(&wasm);
                let response = load.send().promise.await?;
                let executor = ww::cell::executable::loaded_bytecode(&wasm, response.get()?)
                    .expect("valid bytecode load reply");

                test(executor).await
            })
            .await
    };
    let outcome =
        std::panic::AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(120), exercise))
            .catch_unwind()
            .await;
    pool.shutdown_and_join().await;
    owner.shutdown().await.unwrap();
    match outcome {
        Ok(result) => result.expect("Topic fixture timed out").unwrap(),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

async fn check(test: impl AsyncFnOnce(executor::Client) -> capnp::Result<()>) {
    check_wasm("TOPIC_WASM", test).await;
}

async fn check_discovery(test: impl AsyncFnOnce(executor::Client) -> capnp::Result<()>) {
    check_wasm("DISCOVERY_WASM", test).await;
}

async fn fanout(executor: executor::Client) -> capnp::Result<()> {
    let gates = Rc::new(Gates {
        ready: Barrier::new(3),
        payload_cancelled: Barrier::new(2),
        finished: Barrier::new(3),
    });
    let topic = Topic::new();
    let publisher: publisher::Client = capnp_rpc::new_client_from_rc(topic.clone());
    let payload: subscriber::Client<payload::Owned> =
        capnp_rpc::new_client_from_rc(topic.payload.clone());
    let frame: subscriber::Client<frame::Owned> =
        capnp_rpc::new_client_from_rc(topic.frame.clone());

    // Spawn the publisher first to exercise the readiness barrier.
    let publisher_cell = spawn(&executor, &gates, "publisher", publisher.client).await?;
    let payload_cell = spawn(&executor, &gates, "payload", payload.client).await?;
    let frame_cell = spawn(&executor, &gates, "frame", frame.client).await?;
    tokio::try_join!(
        check_exit("publisher", &publisher_cell),
        check_exit("payload", &payload_cell),
        check_exit("frame", &frame_cell)
    )?;
    assert_eq!(
        *topic.trace.borrow(),
        [
            (b"first".to_vec(), true, true),
            (vec![0, 255], true, true),
            (b"third".to_vec(), false, true),
            (b"last".to_vec(), false, true),
        ]
    );
    assert!(topic.payload.consumer.borrow().is_none());
    assert!(topic.frame.consumer.borrow().is_none());
    assert_eq!(topic.payload.cancel_calls.get(), 1);
    assert_eq!(topic.frame.cancel_calls.get(), 1);
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_cells_fan_out_then_cancel_one_subscriber() {
    check(fanout).await;
}
