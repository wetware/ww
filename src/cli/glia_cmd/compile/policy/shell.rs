//! An ordinary Executor restricted to launching one signed interactive Cell.
//! Return its owning Process directly. The client needs the independent
//! bootstrap control stream, pipes, termination request and completion wait.
use super::*;

pub(super) const NAME: &str = "glia.shell";
pub(super) const PATH: &str = "bin/glia/shell.wasm";

pub(super) fn approved(installed: &Installed, pin: Option<&str>) -> Option<Cid> {
    let digest = installed.signed_hash(PATH)?;
    if hex::encode(digest) != pin? {
        return None;
    }
    image(installed)
}

pub(super) fn image(installed: &Installed) -> Option<Cid> {
    let id = installed.image(PATH)?;
    // A shell designation must never expose an installed compiler or PID0.
    (!PATHS
        .into_iter()
        .chain(["boot/kernel.wasm", POLICY])
        .any(|path| installed.image(path) == Some(id)))
    .then_some(id)
}

pub(super) async fn acquire(
    policy: &SourcePolicy,
    host: [u8; 32],
    expected: Cid,
    images: &ApplicationImages,
) -> Result<Shell> {
    let _slot = ACQUISITION.try_acquire().context("image selection busy")?;
    let approved = Approval {
        guard: &policy.guard,
        root: policy.root,
        descriptor: policy.descriptor,
        recipient: policy.recipient,
        paths: [PATH],
    };
    let selected = policy.installed.select(approved, &policy.recipient).await?;
    let [bytes] = selected.images;
    ensure!(
        cell::routing_key::derive(&bytes) == expected,
        "shell image mismatch"
    );
    let library = policy
        .installed
        .standard_library_directory(&selected.generation)
        .await?;
    let tool = tool(images, 0, bytes)?;
    let public = libp2p::identity::ed25519::PublicKey::try_from_bytes(&host)?;
    let peer = libp2p::identity::PublicKey::from(public).to_peer_id();
    Ok(Shell {
        tool,
        generation: selected.generation,
        guard: policy.guard.clone(),
        peer,
        library: library.map(|cid| format!("{}=/ipfs/{cid}", super::super::STDLIB_ENV)),
    })
}

pub(super) struct Shell {
    tool: Tool,
    generation: Generation,
    guard: EpochGuard,
    peer: libp2p::PeerId,
    library: Option<String>,
}

fn denied() -> capnp::Error {
    capnp::Error::failed("shell launch denied".into())
}

impl executor::Server for Shell {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        self.tool
            .verify(&self.generation)
            .await
            .map_err(|_| denied())?;
        results.get().set_cid(&self.tool.expected.to_bytes());
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        mut r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let args = p.get()?;
        if args.has_membrane()
            || !args.get_pipe_stderr()
            || !args.get_args()?.is_empty()
            || !args.get_env()?.is_empty()
        {
            return Err(denied());
        }
        self.tool
            .verify(&self.generation)
            .await
            .map_err(|_| denied())?;
        let mut launch = binding::spawn_request(&self.tool.client, &p)?;
        launch.get().set_pipe_stderr(true);
        launch.get().set_membrane(authority::membrane_client(
            self.guard.receiver.clone(),
            self.peer.to_bytes(),
        ));
        if let Some(library) = &self.library {
            let mut env = launch.get().init_env(1);
            env.set(0, library.as_str());
        }
        // The Host checks the Executor's issuance epoch again at admission
        // and handoff. Do not race a dispatched reply against notification.
        let pending = {
            let _live = self.generation.live().map_err(|_| denied())?;
            launch.send().promise
        };
        let response = pending.await?;
        let _live = self.generation.live().map_err(|_| denied())?;
        r.set(response.get()?)
    }
}
