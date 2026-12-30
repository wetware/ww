use super::*;
use authority::Epoch;
use std::{cell::Cell, future::Future};
use tokio::sync::{watch, Notify};

const ARTIFACT: &[u8] = b"first accepted bytes";

#[derive(Default)]
struct Calls {
    origin: capnp::private::capability::InvocationOrigin,
    loads: Cell<usize>,
    launches: Cell<usize>,
    reject_load: Cell<bool>,
    substitute: Cell<bool>,
    loading: Notify,
    loaded: Notify,
    started: Notify,
    reply: Notify,
    killed: Notify,
    waiting: Notify,
    cleanup: Notify,
    lose_wait: Cell<bool>,
}

#[derive(Clone, Default)]
struct Backend(Rc<Calls>);

impl runtime::Server for Backend {
    async fn load(
        self: Rc<Self>,
        p: runtime::LoadParams,
        mut r: runtime::LoadResults,
    ) -> capnp::Result<()> {
        let ww::system_capnp::executable::Bytecode(bytes) = p.get()?.get_executable()?.which()?
        else {
            return Err(denied());
        };
        assert_eq!(bytes?, ARTIFACT);
        self.0.loads.set(self.0.loads.get() + 1);
        self.0.loading.notify_one();
        self.0.loaded.notified().await;
        if self.0.reject_load.get() {
            return Err(denied());
        }
        r.get()
            .init_outcome()
            .init_loaded()
            .set_executable_cid(&cell::routing_key::derive(ARTIFACT).to_bytes());
        r.get()
            .set_executor(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }
}

impl executor::Server for Backend {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut r: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        let bytes = if self.0.substitute.get() {
            b"other"
        } else {
            ARTIFACT
        };
        r.get()
            .set_cid(&cell::routing_key::derive(bytes).to_bytes());
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        mut r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        assert_eq!(p.hook.invocation_origin(), Some(self.0.origin.clone()));
        self.0.launches.set(self.0.launches.get() + 1);
        let args = p.get()?;
        assert!(args.get_pipe_stderr());
        assert_eq!(args.get_args()?.get(0)?.to_str()?, "edited.glia");
        assert!(args.get_env()?.is_empty());
        let reply = args.get_membrane()?.graft_request().send().promise.await?;
        let child = reply.get()?;
        assert_eq!(child.get_peer_id()?, b"verified");
        assert!(!child.has_runtime() && !child.has_identity() && !child.has_authority());
        assert!(!child.has_stat() && !child.has_routing() && !child.has_network());
        assert!(child.get_extras()?.is_empty());
        self.0.started.notify_one();
        self.0.reply.notified().await;
        r.get()
            .set_process(capnp_rpc::new_client(self.as_ref().clone()));
        Ok(())
    }
}

impl process::Server for Backend {
    async fn kill(
        self: Rc<Self>,
        _: process::KillParams,
        _: process::KillResults,
    ) -> capnp::Result<()> {
        self.0.killed.notify_one();
        Ok(())
    }
    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut r: process::WaitResults,
    ) -> capnp::Result<()> {
        self.0.waiting.notify_one();
        self.0.cleanup.notified().await;
        if self.0.lose_wait.get() {
            return Err(denied());
        }
        r.get().set_exit_code(0);
        Ok(())
    }
}

struct Login {
    epochs: watch::Sender<Epoch>,
    receipt: Receipt,
    command: executor::Client,
    calls: Rc<Calls>,
}
impl Login {
    fn new(pool: &'static Semaphore) -> Self {
        let root = cell::routing_key::derive(b"same root");
        let (epochs, receiver) = watch::channel(Epoch {
            seq: 0,
            root: Some(root),
            head: vec![],
        });
        let generation = Generation::for_test(
            EpochGuard {
                issued_seq: 0,
                receiver: receiver.clone(),
            },
            root,
        );
        let backend = Backend::default();
        let calls = backend.0.clone();
        let (pending, command) = pair(
            generation,
            authority::membrane_client(receiver, b"verified".to_vec()),
            capnp_rpc::new_client(backend),
            pool.try_acquire().unwrap(),
        );
        Self {
            epochs,
            receipt: pending.activate(),
            command,
            calls,
        }
    }
    fn accept(&self) {
        self.receipt.accept(&Rc::new(ARTIFACT.to_vec()));
    }
    fn launch(&self) -> impl Future<Output = capnp::Result<()>> + use<> {
        let mut launch = self.command.spawn_request();
        launch
            .hook
            .set_invocation_origin(self.calls.origin.clone())
            .unwrap();
        launch.get().set_pipe_stderr(true);
        launch.get().set_membrane(authority::membrane_client(
            self.epochs.subscribe(),
            b"untrusted".to_vec(),
        ));
        launch.get().init_args(1).set(0, "edited.glia");
        let pending = launch.send().promise;
        async move {
            pending.await?.get()?.get_process()?;
            Ok(())
        }
    }
}

async fn exercise(test: impl Future<Output = ()>) {
    tokio::task::LocalSet::new()
        .run_until(tokio::time::timeout(Duration::from_secs(5), test))
        .await
        .unwrap();
}

#[tokio::test]
async fn first_result_only_and_single_dispatch_across_aliases() {
    static POOL: Semaphore = Semaphore::const_new(2);
    exercise(async {
        let user = Login::new(&POOL);
        let other = Login::new(&POOL);
        assert!(user.launch().await.is_err());
        user.accept();
        user.receipt.accept(&Rc::new(b"substitution".to_vec()));
        assert!(other.launch().await.is_err());
        let alias = user.command.clone();
        let info = alias.executable_cid_request().send().promise.await.unwrap();
        assert_eq!(
            info.get().unwrap().get_cid().unwrap(),
            cell::routing_key::derive(ARTIFACT).to_bytes()
        );
        let running = tokio::task::spawn_local(user.launch());
        user.calls.loading.notified().await;
        assert!(user.launch().await.is_err());
        assert!(alias.executable_cid_request().send().promise.await.is_err());
        user.calls.loaded.notify_one();
        user.calls.started.notified().await;
        user.calls.reply.notify_one();
        running.await.unwrap().unwrap();
        user.calls.waiting.notified().await;
        assert!(POOL.try_acquire().is_err());
        user.calls.cleanup.notify_one();
        let _slot = POOL.acquire().await.unwrap();
        user.accept();
        assert!(user.launch().await.is_err());
        assert_eq!((user.calls.loads.get(), user.calls.launches.get()), (1, 1));
        assert_eq!(other.calls.loads.get(), 0);
    })
    .await;
}

#[tokio::test]
async fn substituted_loader_reply_and_retirement_during_load_cannot_dispatch() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let first = Login::new(&POOL);
        first.accept();
        first.calls.substitute.set(true);
        first.calls.loaded.notify_one();
        assert!(first.launch().await.is_err());
        assert!(first.launch().await.is_err());
        assert_eq!(first.calls.launches.get(), 0);
        let next = Login::new(&POOL);
        next.accept();
        let pending = tokio::task::spawn_local(next.launch());
        next.calls.loading.notified().await;
        next.epochs.send_modify(|e| e.seq += 1);
        assert!(pending.await.unwrap().is_err());
        assert_eq!(next.calls.launches.get(), 0);
        assert_eq!(POOL.available_permits(), 1);
    })
    .await;
}

#[tokio::test]
async fn stale_unused_grant_releases_its_slot_and_cannot_follow_replacement() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let old = Login::new(&POOL);
        old.accept();
        old.epochs.send_modify(|e| e.seq += 1);
        assert!(old
            .command
            .executable_cid_request()
            .send()
            .promise
            .await
            .is_err());
        assert!(old.launch().await.is_err());
        drop(POOL.acquire().await.unwrap());
        let new = Login::new(&POOL);
        old.accept();
        assert!(new.launch().await.is_err());
        new.accept();
        drop(new.epochs);
        assert!(new
            .command
            .executable_cid_request()
            .send()
            .promise
            .await
            .is_err());
        drop(POOL.acquire().await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn late_owner_after_retirement_is_terminated_and_waited_under_saturation() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let user = Login::new(&POOL);
        user.accept();
        user.calls.loaded.notify_one();
        let pending = tokio::task::spawn_local(user.launch());
        user.calls.started.notified().await;
        user.epochs.send_modify(|e| e.seq += 1);
        assert!(pending.await.unwrap().is_err());
        assert_eq!(POOL.available_permits(), 0);
        user.calls.reply.notify_one();
        user.calls.killed.notified().await;
        user.calls.waiting.notified().await;
        assert_eq!(POOL.available_permits(), 0);
        user.calls.cleanup.notify_one();
        drop(POOL.acquire().await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn cancelled_request_cannot_abandon_a_late_spawn_or_retry_it() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let user = Login::new(&POOL);
        user.accept();
        user.calls.loaded.notify_one();
        let pending = tokio::task::spawn_local(user.launch());
        user.calls.started.notified().await;
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        assert!(user.launch().await.is_err());
        assert_eq!(POOL.available_permits(), 0);
        user.calls.reply.notify_one();
        user.calls.killed.notified().await;
        user.calls.waiting.notified().await;
        assert_eq!(POOL.available_permits(), 0);
        user.calls.cleanup.notify_one();
        drop(POOL.acquire().await.unwrap());
        assert_eq!(user.calls.launches.get(), 1);
    })
    .await;
}

#[tokio::test]
async fn missing_cleanup_evidence_keeps_the_program_charged() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let user = Login::new(&POOL);
        user.accept();
        user.calls.loaded.notify_one();
        user.calls.lose_wait.set(true);
        user.calls.reply.notify_one();
        user.launch().await.unwrap();
        user.calls.waiting.notified().await;
        user.calls.cleanup.notify_one();
        let backend = Rc::downgrade(&user.calls);
        drop(user);
        // Wait until the backend and the last pending call have gone away.
        while backend.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
        assert_eq!(POOL.available_permits(), 0);
    })
    .await;
}

#[tokio::test]
async fn rejected_load_consumes_the_accepted_command_before_any_spawn() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let user = Login::new(&POOL);
        user.accept();
        user.calls.reject_load.set(true);
        user.calls.loaded.notify_one();
        assert!(user.launch().await.is_err());
        assert_eq!(POOL.available_permits(), 1);
        user.calls.reject_load.set(false);
        user.calls.loaded.notify_one();
        user.accept();
        assert!(user.launch().await.is_err());
        assert_eq!((user.calls.loads.get(), user.calls.launches.get()), (1, 0));
    })
    .await;
}

#[tokio::test]
async fn invalid_launch_keeps_the_receipt_but_cancelled_load_consumes_it() {
    static POOL: Semaphore = Semaphore::const_new(1);
    exercise(async {
        let user = Login::new(&POOL);
        user.accept();
        let alias = user.command.clone();
        let mut invalid = alias.spawn_request();
        invalid.get().set_pipe_stderr(true);
        invalid.get().set_membrane(authority::membrane_client(
            user.epochs.subscribe(),
            b"untrusted".to_vec(),
        ));
        invalid.get().init_env(1).set(0, "OTHER=1");
        assert!(invalid.send().promise.await.is_err());
        assert_eq!(user.calls.loads.get(), 0);
        assert!(alias.executable_cid_request().send().promise.await.is_ok());

        let pending = tokio::task::spawn_local(user.launch());
        user.calls.loading.notified().await;
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        user.accept();
        assert!(alias.executable_cid_request().send().promise.await.is_err());
        assert!(user.launch().await.is_err());
        drop(POOL.acquire().await.unwrap());
        assert_eq!((user.calls.loads.get(), user.calls.launches.get()), (1, 0));
    })
    .await;
}
