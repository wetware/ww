//! Private composition of ordinary Executors. The dispatcher owns every
//! backend reply and wait independently of the exported Process.
use super::{Generation, Mode, Tools};
use anyhow::{ensure, Context, Result};
use cell::sched::MAX_COMPONENT_BYTES;
use rpc::{CellInstanceId, CleanupObserver};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use tokio::sync::{oneshot, watch, Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;
use ww::system_capnp::{byte_stream, executor, membrane, process};

mod delivery;
mod stage;
use stage::{Stage, Transfer};

const DRIVER: usize = 0;
const FRONTEND: usize = 1;
const ASSEMBLER: usize = 2;
// Admit one complete pipeline per process. A lost lifecycle result consumes
// its slots until an operator reconciles the backend offline.
pub(super) static LAUNCHES: Semaphore = Semaphore::const_new(3);
type Slot = SemaphorePermit<'static>;

pub(super) struct Charge(pub(super) Option<Slot>);
impl Drop for Charge {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            slot.forget();
        }
    }
}

// These Host adapters replace the caller's arguments and membrane. Preserve
// the invoker of this specific RPC independently of the committed grant owner.
pub(super) fn spawn_request(
    client: &executor::Client,
    call: &executor::SpawnParams,
) -> capnp::Result<
    capnp::capability::Request<executor::spawn_params::Owned, executor::spawn_results::Owned>,
> {
    let mut request = client.spawn_request();
    if let Some(origin) = call.hook.invocation_origin() {
        request.hook.set_invocation_origin(origin)?;
    }
    Ok(request)
}

struct Build {
    tools: Rc<Tools>,
    unused: RefCell<[Option<Slot>; 3]>,
    observers: RefCell<Vec<CleanupObserver>>,
    stop: CancellationToken,
    cancelled: watch::Receiver<bool>,
    transfers: [Transfer; 2],
    validated: RefCell<Vec<u8>>,
}

// Own the reservation from preflight through handoff. Retained role
// capabilities cannot keep unused slots after the requester disappears.
struct Scope(Rc<Build>);
impl Drop for Scope {
    fn drop(&mut self) {
        self.0.close();
        self.0.stop.cancel();
    }
}

impl Build {
    fn reserve(
        tools: Rc<Tools>,
        pool: &'static Semaphore,
        cancelled: watch::Receiver<bool>,
    ) -> Result<Rc<Self>> {
        let mut budget = pool
            .try_acquire_many(tools.mode.roles() as u32)
            .context("launch capacity exhausted")?;
        let driver = budget.split(1);
        let frontend = if tools.mode == Mode::Source {
            budget.split(1)
        } else {
            None
        };
        let assembler = budget.split(1);
        Ok(Rc::new(Self {
            tools,
            unused: RefCell::new([driver, frontend, assembler]),
            observers: RefCell::new(Vec::new()),
            stop: CancellationToken::new(),
            cancelled,
            transfers: Default::default(),
            validated: Default::default(),
        }))
    }

    fn generation(&self) -> &Generation {
        &self.tools.generation
    }

    fn active(&self) -> bool {
        !self.stop.is_cancelled() && !*self.cancelled.borrow()
    }

    fn close(&self) {
        self.unused.borrow_mut().fill_with(|| None);
    }

    async fn dispatch(
        &self,
        role: usize,
        call: &executor::SpawnParams,
        membrane: membrane::Client,
    ) -> Result<(process::Client, CellInstanceId)> {
        let (tool, args): (_, &[&str]) = match role {
            DRIVER => (&self.tools.driver, self.tools.mode.driver_args()),
            FRONTEND => match (self.tools.mode, &self.tools.frontend) {
                (Mode::Source, Some(frontend)) => (frontend, &["frontend"]),
                _ => anyhow::bail!("unknown stage"),
            },
            ASSEMBLER => (&self.tools.assembler, &["assembler"]),
            _ => anyhow::bail!("unknown stage"),
        };
        let mut request = spawn_request(&tool.client, call)?;
        request.get().set_pipe_stderr(true);
        request.get().set_membrane(membrane);
        let mut argv = request.get().init_args(args.len() as u32);
        for (i, arg) in args.iter().enumerate() {
            argv.set(i as u32, *arg);
        }
        if role == FRONTEND {
            if let Some(library) = &self.tools.library {
                let value = format!("{}=/ipfs/{library}", super::STDLIB_ENV);
                let mut env = request.get().init_env(1);
                env.set(0, value.as_str());
            }
        }
        let (send, recv) = oneshot::channel();
        {
            let _live = self.generation().live()?;
            ensure!(self.active(), "launch cancelled");
            if self.tools.mode == Mode::Source && role == ASSEMBLER {
                ensure!(self.transfers[0].complete(), "frontend incomplete");
            }
            let slot = self.unused.borrow_mut()[role]
                .take()
                .context("launch unavailable")?;
            let (done, observer) = rpc::cleanup_channel();
            self.observers.borrow_mut().push(observer);
            let mut charge = Charge(Some(slot));
            let stop = self.stop.clone();
            let pending = request.send().promise;
            // Do not race the reply against cancellation. Even a late owner
            // requires termination and a private, independently observed wait.
            tokio::task::spawn_local(async move {
                let Ok(reply) = pending.await else {
                    stop.cancel();
                    return;
                };
                let Ok(result) = reply.get() else {
                    stop.cancel();
                    return;
                };
                let Ok(owner) = result.get_process() else {
                    stop.cancel();
                    return;
                };
                let wait = owner.wait_request().send().promise;
                let id = CellInstanceId::from_spawn_result(result).ok().flatten();
                if stop.is_cancelled()
                    || !id.is_some_and(|id| send.send((owner.clone(), id)).is_ok())
                {
                    stop.cancel();
                }
                tokio::pin!(wait);
                let result = tokio::select! {
                    biased;
                    _=stop.cancelled()=>{
                        let kill=owner.kill_request().send().promise;
                        tokio::select!{ _=kill=>wait.await, result=&mut wait=>result }
                    }
                    result=&mut wait=>result,
                };
                match result.and_then(|r| Ok(r.get()?.get_exit_code())) {
                    Ok(code) => {
                        drop(charge.0.take());
                        done.cleaned(code);
                    }
                    Err(_) => {
                        stop.cancel();
                        let _request = owner.kill_request().send();
                    }
                }
            });
        }
        let owner = self
            .generation()
            .until_retired(async {
                tokio::select! {
                    biased;
                    _ = self.stop.cancelled() => anyhow::bail!("launch stopped"),
                    reply = recv => Ok(reply?),
                }
            })
            .await?;
        ensure!(self.active(), "launch stopped");
        Ok(owner)
    }

    async fn cleanup(&self) -> Result<Vec<i32>> {
        self.close();
        let observers = self.observers.borrow().clone();
        let mut exits = Vec::new();
        for observer in observers {
            exits.push(
                observer
                    .wait()
                    .await
                    .map_err(|_| anyhow::anyhow!("cleanup unconfirmed"))?,
            );
        }
        Ok(exits)
    }
}

struct Empty;
impl membrane::Server for Empty {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(b"glia-driver");
        Ok(())
    }
}

enum Roles {
    Source([executor::Client; 2]),
    Wat(executor::Client),
}
impl membrane::Server for Roles {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut out = results.get();
        out.set_peer_id(b"glia");
        match self.as_ref() {
            Roles::Source(clients) => {
                let mut extras = out.init_extras(2);
                for (i, name) in ["glia.frontend", "glia.assembler"].into_iter().enumerate() {
                    let mut item = extras.reborrow().get(i as u32);
                    item.set_name(name);
                    item.init_cap()
                        .set_as_capability(clients[i].client.clone().hook);
                }
            }
            Roles::Wat(assembler) => {
                let mut extras = out.init_extras(1);
                let mut item = extras.reborrow().get(0);
                item.set_name("glia.assembler");
                item.init_cap()
                    .set_as_capability(assembler.client.clone().hook);
            }
        }
        Ok(())
    }
}

fn denied() -> capnp::Error {
    capnp::Error::failed("scoped launch refused".into())
}

pub(super) struct Bound(pub(super) Rc<Tools>, pub(super) super::program::Receipt);
impl executor::Server for Bound {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        self.0.verify().await.map_err(|_| denied())?;
        results.get().set_cid(&self.0.driver.expected.to_bytes());
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        mut r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let args = p.get()?;
        let expected = self.0.mode.driver_args();
        // Never graft caller authority or accept a caller-selected program.
        if args.has_membrane()
            || !args.get_env()?.is_empty()
            || !args.get_pipe_stderr()
            || args.get_args()?.len() != 2
            || args.get_args()?.get(0)?.to_str()? != expected[0]
            || args.get_args()?.get(1)?.to_str()? != expected[1]
        {
            return Err(denied());
        }
        let (kill, cancelled) = watch::channel(false);
        let build = Build::reserve(self.0.clone(), &LAUNCHES, cancelled)
            .map_err(|_| capnp::Error::overloaded("launch capacity exhausted".into()))?;
        let scope = Scope(build.clone());
        self.0.verify().await.map_err(|_| denied())?;
        let roles = match self.0.mode {
            Mode::Source => Roles::Source(
                [FRONTEND, ASSEMBLER].map(|role| capnp_rpc::new_client(Stage(build.clone(), role))),
            ),
            Mode::Wat => Roles::Wat(capnp_rpc::new_client(Stage(build.clone(), ASSEMBLER))),
        };
        let (driver, id) = build
            .dispatch(DRIVER, &p, capnp_rpc::new_client(roles))
            .await
            .map_err(|_| denied())?;
        let _live = self.0.generation.live().map_err(|_| denied())?;
        r.get().init_instance_id().set_bytes(id.as_bytes());
        r.get()
            .set_process(delivery::project(scope, driver, kill, self.1.clone()));
        Ok(())
    }
}
