//! Trusted, build-local provisioning for the Glia qualification harness.
//! The client supplies neither paths nor an image loader. Only the provisioner
//! sees the complete set. Delegation to the driver is a separate operation.
use anyhow::{ensure, Context, Result};
use authority::{Epoch, EpochGuard};
use cell::{engine::RuntimeEngine, sched::MAX_COMPONENT_BYTES};
use cid::Cid;
use ed25519_dalek::VerifyingKey;
use release::descriptor::{Artifact, AuthenticatedRelease};
use std::{future::Future, rc::Rc};

use tokio::sync::{mpsc, watch};
use ww::{
    services::CompileRequest,
    system_capnp::{executor, runtime},
};

#[path = "capacity.rs"]
mod capacity;
pub(super) use capacity::Pool;

#[path = "delegation.rs"]
mod delegation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    CoreWat,
    ComponentWat,
    Source,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DriverProfile {
    Probe,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Driver,
    Frontend,
    Assembler,
}

impl Role {
    pub(super) fn path(self) -> &'static str {
        match self {
            Self::Driver => "bin/glia/driver.wasm",
            Self::Frontend => "bin/glia/frontend.wasm",
            Self::Assembler => "bin/glia/assembler.wasm",
        }
    }
}

/// Issued by trusted fixture setup for one live deployment. The expected
/// descriptor comes from provisioning, never from a caller's release locator.
pub(super) struct Generation {
    binding: Rc<Binding>,
    runtime: runtime::Client,
    pool: Pool,
}

// Propagate the original observation, never Runtime or a resampled epoch.
struct Binding {
    guard: EpochGuard,
    root: Cid,
    descriptor: Cid,
    profile: DriverProfile,
}

impl Generation {
    pub(super) fn bind(
        pool: &Pool,
        receiver: watch::Receiver<Epoch>,
        descriptor: Cid,
        engine: RuntimeEngine,
        compiler: mpsc::Sender<CompileRequest>,
    ) -> Result<Self> {
        Self::bind_profile(
            pool,
            receiver,
            descriptor,
            engine,
            compiler,
            DriverProfile::Probe,
        )
    }

    fn bind_profile(
        pool: &Pool,
        mut receiver: watch::Receiver<Epoch>,
        descriptor: Cid,
        engine: RuntimeEngine,
        compiler: mpsc::Sender<CompileRequest>,
        profile: DriverProfile,
    ) -> Result<Self> {
        let (issued_seq, root) = {
            let epoch = receiver.borrow_and_update();
            (
                epoch.seq,
                epoch.root.context("deployment has no active root")?,
            )
        };
        let guard = EpochGuard {
            issued_seq,
            receiver,
        };
        // Construct the Runtime here. A supplied Executor's bytecode CID
        // alone cannot establish its issuing Host or lifetime.
        let runtime = ww::launcher::create_runtime_client(
            false,
            guard.clone(),
            engine,
            Some(compiler),
            ww::rpc::CachePolicy::Isolated,
            crate::support::filesystem_resources(),
        );
        let generation = Self {
            pool: pool.clone(),
            binding: Rc::new(Binding {
                guard,
                root,
                descriptor,
                profile,
            }),
            runtime,
        };
        generation.binding.live()?;
        Ok(generation)
    }
}

impl Binding {
    fn live(&self) -> Result<watch::Ref<'_, Epoch>> {
        let epoch = self.guard.receiver.borrow();
        // A watch can coalesce retirement and reactivation between reads.
        let changed = self
            .guard
            .receiver
            .has_changed()
            .context("deployment closed")?;
        ensure!(
            !changed && epoch.seq == self.guard.issued_seq && epoch.root == Some(self.root),
            "stale tool generation"
        );
        Ok(epoch)
    }
}

impl Generation {
    // Check failures as well as successes. A late reply cannot transfer
    // authority or obscure the loss of the original deployment.
    async fn checked<T, E: Into<anyhow::Error>, F: Future<Output = Result<T, E>>>(
        &self,
        work: impl FnOnce() -> F,
    ) -> Result<T> {
        self.binding.live()?;
        let result = work().await;
        self.binding.live()?;
        result.map_err(Into::into)
    }

    async fn load(&self, bytes: Vec<u8>) -> Result<executor::Client> {
        let expected = cell::routing_key::derive(&bytes);
        let mut load = self.runtime.load_request();
        load.get().init_executable().set_bytecode(&bytes);
        let reply = self.checked(|| load.send().promise).await?;
        let tool = cell::executable::loaded_bytecode(&bytes, reply.get()?)?;
        self.verify_executor(&tool, expected).await?;
        if self.binding.profile == DriverProfile::Command {
            // Same per-process fuel ceiling as the command-driver stage suite.
            // Derivation belongs to the provisioner, before any role is exported.
            let mut limits = tool.with_limits_request();
            limits.get().init_lifetime().set_restrict_to(10_000_000_000);
            let bounded = self
                .checked(|| limits.send().promise)
                .await?
                .get()?
                .get_executor()?;
            self.verify_executor(&bounded, expected).await?;
            return Ok(bounded);
        }
        Ok(tool)
    }

    async fn verify_executor(&self, tool: &executor::Client, expected: Cid) -> Result<()> {
        let reply = self
            .checked(|| tool.bytecode_cid_request().send().promise)
            .await?;
        let identity = reply.get()?;
        ensure!(
            identity.get_cid()?.to_str()? == expected.to_string(),
            "wrong Executor bytecode"
        );
        ensure!(
            identity.get_supports_piped_stderr(),
            "tool lacks piped stderr"
        );
        Ok(())
    }
}

/// A provisioned grant, never constructed from request arguments. An operator
/// may approve an entire alternative set for this exact generation. Never
/// combine per-role fallbacks from the signed and overlaid inventories.
pub(super) struct Grant<'a> {
    pub generation: &'a Generation,
    pub recipient: VerifyingKey,
    pub mode: Mode,
    pub roles: &'a [Role],
    pub overlay: Option<&'a [Artifact]>,
}

/// The provisioner retains the driver. Only the sibling Executors can be
/// delegated as `glia.frontend` and `glia.assembler` in the driver membrane.
pub(super) struct Admitted<'a> {
    grant: &'a Grant<'a>,
    driver: executor::Client,
    frontend: Option<executor::Client>,
    assembler: executor::Client,
}

impl Admitted<'_> {
    pub(super) fn has_frontend(&self) -> bool {
        self.frontend.is_some()
    }

    pub(super) async fn verify(&self, role: Role, expected: Cid) -> Result<()> {
        let tool = match role {
            Role::Driver => &self.driver,
            Role::Frontend => self.frontend.as_ref().context("missing frontend")?,
            Role::Assembler => &self.assembler,
        };
        self.grant.generation.verify_executor(tool, expected).await
    }
}

impl Grant<'_> {
    /// The harness supplies the authenticated peer and trusted root reader.
    /// Only the requested mode comes from the client.
    pub(super) async fn admit(
        &self,
        recipient: VerifyingKey,
        mode: Mode,
        release: &AuthenticatedRelease,
        read: impl AsyncFn(Cid, &'static str) -> Result<Vec<u8>>,
    ) -> Result<Admitted<'_>> {
        use Role::*;
        let source = mode == Mode::Source;
        let required: &[Role] = if source {
            &[Driver, Frontend, Assembler]
        } else {
            &[Driver, Assembler]
        };
        ensure!(
            recipient == self.recipient
                && mode == self.mode
                && self.roles.len() == required.len()
                && required.iter().all(|role| self.roles.contains(role)),
            "tool grant denied"
        );
        let generation = self.generation;
        generation.binding.live()?;
        ensure!(
            release.descriptor_cid() == generation.binding.descriptor,
            "unapproved release"
        );
        let baseline = &release.descriptor().deployment.files;
        ensure!(
            generation.binding.profile != DriverProfile::Command || self.overlay.is_none(),
            "command fixture requires its signed inventory"
        );
        let inventory = self.overlay.unwrap_or(baseline);
        // Preflight every role before the first read, then verify every
        // buffer before the first load. No process is spawned by admission.
        let image = |role: Role| -> Result<_> {
            let path = role.path();
            let mut matching = inventory
                .iter()
                .filter(|a| a.path.strip_prefix("fhs/") == Some(path));
            let artifact = matching
                .next()
                .with_context(|| format!("missing tool {path}"))?;
            ensure!(matching.next().is_none(), "ambiguous tool {path}");
            ensure!(
                (1..=MAX_COMPONENT_BYTES as u64).contains(&artifact.size),
                "invalid tool size {path}"
            );
            Ok((path, artifact))
        };
        let driver = image(Driver)?;
        let frontend = source.then(|| image(Frontend)).transpose()?;
        let assembler = image(Assembler)?;
        let verify = async |(path, artifact): (&'static str, &Artifact)| -> Result<_> {
            let bytes = generation
                .checked(|| read(generation.binding.root, path))
                .await?;
            artifact.verify(&bytes)?;
            Ok(bytes)
        };
        let driver = verify(driver).await?;
        let frontend = match frontend {
            Some(image) => Some(verify(image).await?),
            None => None,
        };
        let assembler = verify(assembler).await?;
        let driver = generation.load(driver).await?;
        let frontend = match frontend {
            Some(bytes) => Some(generation.load(bytes).await?),
            None => None,
        };
        let assembler = generation.load(assembler).await?;
        let _live = generation.binding.live()?;
        Ok(Admitted {
            grant: self,
            driver,
            frontend,
            assembler,
        })
    }
}
