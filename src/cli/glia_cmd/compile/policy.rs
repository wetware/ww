//! Offer constrained installed tools for explicit policy selection.
//! The pinned development configuration retains its private execution ceiling.
use super::*;
use authority::UserId;
use ww::{kernel::RuntimeInputs, launcher::issuance::ExecutionCeiling};

pub(super) mod applications;
mod shell;

const POLICY: &str = "boot/auth.wasm";

const COMMAND: &str = "command.executor";

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Program {
    Denied,
    Fixed(Cid),
    Accepted,
}

impl Program {
    fn select(pin: Option<&str>, accepted: Option<&str>) -> Self {
        match (pin, accepted) {
            (None, Some("1")) => Self::Accepted,
            (Some(_), None) => program_pin(pin).map_or(Self::Denied, Self::Fixed),
            _ => Self::Denied,
        }
    }

    // A built-in command pin must not re-export a signed sibling as the
    // independently authorized command.
    fn independent_of(self, installed: &Installed) -> Self {
        match self {
            Self::Fixed(id) if installed.contains_image(id) => Self::Denied,
            _ => self,
        }
    }
}

// A trusted build may approve one exact program independently of compilation.
// Neither a compiler result nor a caller-selected locator supplies this pin.
fn program_pin(pin: Option<&str>) -> Option<Cid> {
    let text = pin?;
    let cid = ipfs::cid_identity::parse_cid(text).ok()?;
    (cid.to_string() == text && cell::routing_key::is_canonical(&cid)).then_some(cid)
}

pub(crate) async fn configure(
    inputs: RuntimeInputs,
    installed: Option<&Arc<Installed>>,
    guard: EpochGuard,
    root: Cid,
    recipient: VerifyingKey,
) -> RuntimeInputs {
    let Some(installed) = installed else {
        return inputs;
    };
    let Some(pin) = option_env!("WW_GLIA_SOURCE_POLICY_SHA256") else {
        let shell = shell::image(installed);
        return inputs.with_applications(applications::provider(
            installed.clone(),
            recipient,
            shell,
            None,
        ));
    };
    if !installed
        .signed_hash(POLICY)
        .is_some_and(|hash| hex::encode(hash) == pin)
    {
        return inputs;
    }

    // The operator may have overlaid either program. A signed lower layer
    // alone does not authenticate the policy that PID0 actually registers.
    let descriptor = installed.descriptor();
    let approval = Approval {
        guard: &guard,
        root,
        descriptor,
        recipient,
        paths: ["boot/kernel.wasm", POLICY],
    };
    let generation = match installed.select(approval, &recipient).await {
        Ok(selected) => selected.generation,
        Err(error) => {
            tracing::warn!(%error, "Installed policy binding unavailable");
            return inputs;
        }
    };
    let program = Program::select(
        option_env!("WW_GLIA_PROGRAM_CID"),
        option_env!("WW_GLIA_RUN_ACCEPTED"),
    )
    .independent_of(installed);
    let mut images = admission::ToolRole::ALL
        .into_iter()
        .filter_map(|role| installed.image(role.path()))
        .collect::<Vec<_>>();
    let shell = shell::approved(installed, option_env!("WW_GLIA_SHELL_SHA256"));
    images.extend(shell);
    if let Program::Fixed(id) = program {
        images.push(id);
    }
    // Only the opt-in binding can request a private loader. The registrar
    // still intersects this request with both Host and PID0 ceilings.
    let mut ceiling = ExecutionCeiling::images(images, Default::default());
    match program {
        Program::Accepted => ceiling = ceiling.with_inline_runtime(),
        Program::Fixed(id) => ceiling = ceiling.with_direct_acquisition(id),
        Program::Denied => {}
    }
    let offers = applications::provider(
        installed.clone(),
        recipient,
        shell,
        Some((generation.clone(), program)),
    );
    inputs
        .with_applications(offers)
        .with_policy_binding(guard, ceiling, move |_, owner| {
            capnp_rpc::new_client(Development {
                recipient,
                owner,
                program,
                generation: generation.clone(),
            })
        })
}

struct Development {
    recipient: VerifyingKey,
    owner: auth_policy::Client,
    generation: Generation,
    program: Program,
}

impl Development {
    async fn command(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
        cid: Cid,
    ) -> Result<executor::Client> {
        ensure!(params.has_execution(), "execution withheld");
        let issuer = params.get_execution()?;
        // A fixed program is independent of the installed tools. Bind the
        // approved raw CID now even if its block arrives after login.
        let mut request = issuer.executor_request();
        request.get().init_executable().set_cid(&cid.to_bytes());
        request.get().set_acquire(true);
        request
            .get()
            .init_limits()
            .init_wasm()
            .init_lifetime()
            .set_restrict_to(FUEL);
        self.generation
            .until_retired(async { Ok(request.send().promise.await?.get()?.get_executor()?) })
            .await
    }
}

impl auth_policy::Server for Development {
    async fn authorize(
        self: Rc<Self>,
        p: auth_policy::AuthorizeParams,
        mut r: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        // Keep the entire issuer private. Terminal seals it after this single
        // authorization and binds the resulting Executors to the committed ID.
        let params = p.get()?;
        let key = params.get_verifying_key()?;
        if key != self.recipient.as_bytes() {
            r.get().init_decision().set_denied(());
            return Ok(());
        }
        self.generation
            .live()
            .map_err(|_| capnp::Error::failed("retired policy".into()))?;
        let mut grants = Vec::new();
        for entry in params.get_applications()? {
            let name = match entry.get_name()?.to_str()? {
                GRANT => GRANT,
                WAT_GRANT => WAT_GRANT,
                shell::NAME => shell::NAME,
                COMMAND if self.program == Program::Accepted => COMMAND,
                _ => continue,
            };
            grants.push((
                name,
                entry.get_cap().get_as_capability::<executor::Client>()?,
            ));
        }
        if let Program::Fixed(cid) = self.program {
            match self.command(params, cid).await {
                Ok(command) => grants.push((COMMAND, command)),
                Err(error) => tracing::warn!(%error, "Approved command withheld"),
            }
        }
        // A paired policy also selects its own exports. Never add anything
        // to the returned membrane or expose the private execution issuer.
        let mut check = self.owner.authorize_request();
        check.get().set_verifying_key(key);
        let mut list = check.get().init_applications(grants.len() as u32);
        for (i, (name, client)) in grants.into_iter().enumerate() {
            let mut entry = list.reborrow().get(i as u32);
            entry.set_name(name);
            entry.init_cap().set_as_capability(client.client.hook);
        }
        let response = check.send().promise.await?;
        let decision = response.get()?.get_decision()?;
        let user = UserId::from_public_key(&self.recipient)
            .map_err(|_| capnp::Error::failed("invalid owner".into()))?;
        let _live = self
            .generation
            .live()
            .map_err(|_| capnp::Error::failed("retired policy".into()))?;
        if let auth_policy::decision::Granted(grant) = decision.which()? {
            if grant.get_user_id()?.get_bytes()? == user.to_bytes() {
                let mut out = r.get().init_decision().init_granted();
                out.reborrow().init_user_id().set_bytes(&user.to_bytes());
                out.set_session(grant.get_session()?);
                return Ok(());
            }
        }
        r.get().init_decision().set_denied(());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_permission_is_explicit_and_exclusive() {
        let cid = cell::routing_key::derive(b"fixed");
        let text = cid.to_string();
        assert_eq!(Program::select(None, None), Program::Denied);
        assert_eq!(Program::select(Some(&text), None), Program::Fixed(cid));
        assert_eq!(Program::select(None, Some("1")), Program::Accepted);
        for value in ["", "0", "true", "1 "] {
            assert_eq!(Program::select(None, Some(value)), Program::Denied);
        }
        for pin in ["", "bad", &text] {
            assert_eq!(Program::select(Some(pin), Some("1")), Program::Denied);
        }
    }

    #[test]
    fn only_a_canonical_program_identity_enables_the_grant() {
        let id = cell::routing_key::derive(b"approved");
        assert_eq!(program_pin(Some(&id.to_string())), Some(id));
        let other_codec = Cid::new_v1(0x70, *id.hash());
        for pin in [
            None,
            Some(""),
            Some("command.executor"),
            Some(&format!("/ipfs/{id}")),
            Some(&other_codec.to_string()),
        ] {
            assert!(program_pin(pin).is_none());
        }
    }
}

#[cfg(test)]
mod login_tests;
