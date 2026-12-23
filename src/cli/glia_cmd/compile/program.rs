//! One independent run permission per verified login. The compiler side
//! gets only a weak, write-once destination for the supervisor's decision.
use super::*;
use std::{
    cell::{OnceCell, RefCell},
    rc::Weak,
};
use tokio::sync::{oneshot, SemaphorePermit};
use ww::system_capnp::runtime;

// Two outstanding run permissions allow a second session while one program
// runs. Each can retain at most one MAX_COMPONENT_BYTES result. This pool
// is separate from compiler admission and shared across generations.
static PROGRAMS: Semaphore = Semaphore::const_new(2);

type ResultCell = OnceCell<Rc<Vec<u8>>>;

#[derive(Clone, Default)]
pub(super) struct Receipt(Weak<ResultCell>);

impl Receipt {
    // Called synchronously under the build's cancellation and epoch guards.
    pub(super) fn accept(&self, bytes: &Rc<Vec<u8>>) {
        if let Some(cell) = self.0.upgrade() {
            let _ = cell.set(bytes.clone());
        }
    }
}

struct Permission {
    result: Rc<ResultCell>,
    loader: runtime::Client,
    slot: SemaphorePermit<'static>,
    _release: oneshot::Sender<()>,
}

struct Command {
    generation: Generation,
    child: membrane::Client,
    permission: Rc<RefCell<Option<Permission>>>,
}

pub(super) async fn issue(
    bound: &mut binding::Bound,
    policy: &SourcePolicy,
    params: auth_policy::authorize_params::Reader<'_>,
) -> Result<executor::Client> {
    let generation = &bound.0.generation;
    let slot = PROGRAMS
        .try_acquire()
        .context("program capacity exhausted")?;
    let mut request = params.get_execution()?.runtime_request();
    request.get().init_lifetime().set_restrict_to(FUEL);
    let loader = generation
        .until_retired(async { Ok(request.send().promise.await?.get()?.get_runtime()?) })
        .await?;
    let public = libp2p::identity::ed25519::PublicKey::try_from_bytes(policy.recipient.as_bytes())?;
    let peer = libp2p::identity::PublicKey::from(public).to_peer_id();
    let child = authority::membrane_client(policy.guard.receiver.clone(), peer.to_bytes());
    let (receipt, command) = pair(generation.clone(), child, loader, slot);
    bound.1 = receipt;
    Ok(command)
}

fn pair(
    generation: Generation,
    child: membrane::Client,
    loader: runtime::Client,
    slot: SemaphorePermit<'static>,
) -> (Receipt, executor::Client) {
    let result = Rc::new(OnceCell::new());
    let receipt = Receipt(Rc::downgrade(&result));
    let (release, released) = oneshot::channel();
    let permission = Rc::new(RefCell::new(Some(Permission {
        result,
        loader,
        slot,
        _release: release,
    })));
    // A retained stale capability must not retain an unused reservation.
    // Live checks enforce revocation synchronously, independently of this task.
    let weak = Rc::downgrade(&permission);
    let watch = generation.clone();
    tokio::task::spawn_local(async move {
        if watch
            .until_retired(async { Ok(released.await) })
            .await
            .is_err()
        {
            if let Some(permission) = weak.upgrade() {
                permission.take();
            }
        }
    });
    (
        receipt,
        capnp_rpc::new_client(Command {
            generation,
            child,
            permission,
        }),
    )
}

fn denied() -> capnp::Error {
    capnp::Error::failed("accepted program unavailable".into())
}

async fn load(loader: &runtime::Client, bytes: &[u8]) -> Result<executor::Client> {
    let mut request = loader.load_request();
    request.get().init_executable().set_bytecode(bytes);
    cell::executable::loaded_bytecode(bytes, request.send().promise.await?.get()?)
}

impl executor::Server for Command {
    async fn bytecode_cid(
        self: Rc<Self>,
        _: executor::BytecodeCidParams,
        mut results: executor::BytecodeCidResults,
    ) -> capnp::Result<()> {
        let permission = self.permission.borrow();
        let bytes = permission
            .as_ref()
            .and_then(|p| p.result.get())
            .ok_or_else(denied)?;
        let cid = cell::routing_key::derive(bytes);
        let _live = self.generation.live().map_err(|_| denied())?;
        results.get().set_cid(cid.to_string());
        results.get().set_supports_piped_stderr(true);
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        mut r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let args = p.get()?;
        if !args.has_membrane() || args.has_fuel_policy() || !args.get_pipe_stderr() {
            return Err(denied());
        }
        let argv = args.get_args()?;
        for arg in argv {
            arg?.to_str()?;
        }
        let env = args.get_env()?;
        for entry in env {
            if !matches!(entry?.to_str()?, "WW_STDOUT_TTY=1" | "NO_COLOR=1") {
                return Err(denied());
            }
        }
        // Every alias observes the same claim. No failure after the claim
        // reopens it, including cancellation during load or a lost reply.
        let (bytes, loader, slot) = {
            let _live = self.generation.live().map_err(|_| denied())?;
            let mut state = self.permission.borrow_mut();
            let bytes = state
                .as_ref()
                .and_then(|p| p.result.get())
                .ok_or_else(denied)?
                .clone();
            let grant = state.take().ok_or_else(denied)?;
            (bytes, grant.loader, grant.slot)
        };
        let expected = cell::routing_key::derive(&bytes);
        let client = self
            .generation
            .until_retired(load(&loader, &bytes))
            .await
            .map_err(|_| denied())?;
        let tool = Tool { client, expected };
        tool.verify(&self.generation).await.map_err(|_| denied())?;
        let mut launch = tool.client.spawn_request();
        // An absent Cap'n Proto list reads as an empty list with no
        // element type. Preserve absence instead of copying that reader.
        if !argv.is_empty() {
            launch.get().set_args(argv)?;
        }
        if !env.is_empty() {
            launch.get().set_env(env)?;
        }
        launch.get().set_pipe_stderr(true);
        // Never graft caller-selected capabilities into the program.
        launch.get().set_membrane(self.child.clone());
        let (tx, rx) = oneshot::channel();
        {
            let _live = self.generation.live().map_err(|_| denied())?;
            let mut charge = binding::Charge(Some(slot));
            let pending = launch.send().promise;
            // Keep the dispatch and an independent wait alive across loss
            // of the request. Only the recipient retains the owning Process.
            tokio::task::spawn_local(async move {
                let Ok(reply) = pending.await else { return };
                let Ok(result) = reply.get() else { return };
                let Ok(owner) = result.get_process() else {
                    return;
                };
                let wait = owner.wait_request().send().promise;
                let (handoff, acknowledged) = oneshot::channel();
                // A delivered reply can still fail the final live check or
                // lose its caller before the Process is installed in results.
                let _ = tx.send((reply, handoff));
                let cleanup = if acknowledged.await.is_err() {
                    let kill = owner.kill_request().send().promise;
                    tokio::pin!(wait);
                    tokio::select! {
                        _ = kill => wait.await,
                        result = &mut wait => result,
                    }
                } else {
                    drop(owner);
                    wait.await
                };
                if cleanup.and_then(|r| Ok(r.get()?.get_exit_code())).is_ok() {
                    drop(charge.0.take());
                }
            });
        }
        let (reply, handoff) = self
            .generation
            .until_retired(async { Ok(rx.await?) })
            .await
            .map_err(|_| denied())?;
        let _live = self.generation.live().map_err(|_| denied())?;
        r.set(reply.get()?)?;
        let _ = handoff.send(());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
