//! An ordinary Executor restricted to launching one signed interactive Cell.
//! Return its owning Process directly. The client needs the independent
//! bootstrap control stream, pipes, termination request and completion wait.
use super::*;

pub(super) const NAME: &str = "glia.shell";
const PATH: &str = "bin/glia/shell.wasm";

pub(super) fn approved(installed: &Installed, pin: Option<&str>) -> Option<Cid> {
    let digest = installed.signed_hash(PATH)?;
    if hex::encode(digest) != pin? {
        return None;
    }
    let id = installed.image(PATH)?;
    // A shell designation must never expose an installed compiler or PID0.
    (!PATHS
        .into_iter()
        .chain(["boot/kernel.wasm", POLICY])
        .any(|path| installed.image(path) == Some(id)))
    .then_some(id)
}

impl Development {
    pub(super) async fn shell(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
        expected: Cid,
    ) -> Result<executor::Client> {
        ensure!(params.has_execution(), "execution withheld");
        let offer = params.get_execution()?;
        let _slot = ACQUISITION.try_acquire().context("image selection busy")?;
        let policy = &self.source;
        let key = VerifyingKey::from_bytes(params.get_verifying_key()?.try_into()?)?;
        let approved = Approval {
            guard: &policy.guard,
            root: policy.root,
            descriptor: policy.descriptor,
            recipient: policy.recipient,
            paths: [PATH],
        };
        let selected = policy.installed.select(approved, &key).await?;
        let [bytes] = selected.images;
        ensure!(
            cell::routing_key::derive(&bytes) == expected,
            "shell image mismatch"
        );
        let library = policy
            .installed
            .standard_library_directory(&selected.generation)
            .await?;
        let tool = stage_image(&selected.generation, &offer, bytes).await?;
        let public = libp2p::identity::ed25519::PublicKey::try_from_bytes(key.as_bytes())?;
        let peer = libp2p::identity::PublicKey::from(public).to_peer_id();
        Ok(capnp_rpc::new_client(Shell {
            tool,
            generation: selected.generation,
            guard: policy.guard.clone(),
            peer,
            library: library.map(|cid| format!("{}=/ipfs/{cid}", super::super::STDLIB_ENV)),
        }))
    }
}

struct Shell {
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
    async fn bytecode_cid(
        self: Rc<Self>,
        _: executor::BytecodeCidParams,
        mut results: executor::BytecodeCidResults,
    ) -> capnp::Result<()> {
        self.tool
            .verify(&self.generation)
            .await
            .map_err(|_| denied())?;
        results.get().set_cid(self.tool.expected.to_string());
        results.get().set_supports_piped_stderr(true);
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        mut r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let args = p.get()?;
        if args.has_membrane()
            || args.has_fuel_policy()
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
        let mut launch = self.tool.client.spawn_request();
        launch.get().set_pipe_stderr(true);
        launch.get().set_membrane(authority::membrane_client(
            self.guard.receiver.clone(),
            self.peer.to_bytes(),
        ));
        if let Some(library) = &self.library {
            let mut env = launch.get().init_env(1);
            env.set(0, library.as_str());
        }
        // The native Executor checks its issuance epoch again at admission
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
