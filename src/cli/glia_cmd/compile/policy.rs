//! Pair the development owner decision with the signed installed images.
//! No application binding is installed in a stock build or for a different
//! policy, boot kernel, or generation.
use super::*;
use authority::UserId;
use ww::{kernel::RuntimeInputs, launcher::issuance::ExecutionCeiling};

mod shell;

const POLICY: &str = "boot/auth.wasm";

const COMMAND: &str = "command.executor";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Program {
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
}

// A trusted build may approve one exact program independently of compilation.
// Neither a compiler result nor a caller-selected locator supplies this pin.
fn program_pin(pin: Option<&str>) -> Option<Cid> {
    let text = pin?;
    let cid = ipfs::cid_identity::parse_cid(text).ok()?;
    (cid.to_string() == text
        && cid.codec() == 0x55
        && cid.hash().code() == 0x1e
        && cid.hash().size() == 32)
        .then_some(cid)
}

pub(crate) async fn configure(
    inputs: RuntimeInputs,
    installed: Option<&Arc<Installed>>,
    guard: EpochGuard,
    root: Cid,
    recipient: VerifyingKey,
) -> RuntimeInputs {
    let (Some(installed), Some(pin)) = (installed, option_env!("WW_GLIA_SOURCE_POLICY_SHA256"))
    else {
        return inputs;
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
    let mut program = Program::select(
        option_env!("WW_GLIA_PROGRAM_CID"),
        option_env!("WW_GLIA_RUN_ACCEPTED"),
    );
    let mut images = admission::ToolRole::ALL
        .into_iter()
        .filter_map(|role| installed.image(role.path()))
        .collect::<Vec<_>>();
    let shell = shell::approved(installed, option_env!("WW_GLIA_SHELL_SHA256"));
    images.extend(shell);
    if let Program::Fixed(id) = program {
        if installed.contains_image(id) {
            program = Program::Denied;
        } else {
            images.push(id);
        }
    }
    // Only the opt-in binding can request a private loader. The registrar
    // still intersects this request with both Host and PID0 ceilings.
    let ceiling = if program == Program::Accepted {
        ExecutionCeiling::general(Default::default())
    } else {
        ExecutionCeiling::images(images, Default::default())
    };
    let installed = installed.clone();
    inputs.with_policy_binding(guard, ceiling, move |guard, owner| {
        let source = SourcePolicy {
            installed: installed.clone(),
            guard,
            root,
            descriptor,
            recipient,
        };
        capnp_rpc::new_client(Development {
            source,
            owner,
            program,
            shell,
            generation: generation.clone(),
        })
    })
}

struct Development {
    source: SourcePolicy,
    owner: auth_policy::Client,
    generation: Generation,
    program: Program,
    shell: Option<Cid>,
}

impl Development {
    async fn command(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
        cid: Cid,
    ) -> Result<executor::Client> {
        ensure!(params.has_execution(), "execution withheld");
        let offer = params.get_execution()?;
        let _slot = ACQUISITION.try_acquire().context("image selection busy")?;
        // Never let a missing optional block stall the rest of the login.
        let bytes = self
            .generation
            .until_retired(async {
                tokio::time::timeout(Duration::from_secs(1), self.source.installed.program(cid))
                    .await?
            })
            .await?;
        Ok(stage_image(&self.generation, &offer, bytes).await?.client)
    }
}

impl auth_policy::Server for Development {
    async fn authorize(
        self: Rc<Self>,
        p: auth_policy::AuthorizeParams,
        mut r: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        // Keep the entire offer private. Terminal seals it after this single
        // authorization and binds the resulting Executors to the committed ID.
        let params = p.get()?;
        let key = params.get_verifying_key()?;
        let mut check = self.owner.authorize_request();
        check.get().set_verifying_key(key);
        let response = check.send().promise.await?;
        let decision = response.get()?.get_decision()?;
        let auth_policy::decision::Granted(grant) = decision.which()? else {
            r.get().init_decision().set_denied(());
            return Ok(());
        };
        let user = UserId::from_public_key(&self.source.recipient)
            .map_err(|_| capnp::Error::failed("invalid owner".into()))?;
        if key != self.source.recipient.as_bytes()
            || grant.get_user_id()?.get_bytes()? != user.to_bytes()
        {
            r.get().init_decision().set_denied(());
            return Ok(());
        }
        let base = grant.get_session()?;
        let mut grants = Vec::new();
        match self.source.bind(params).await {
            Ok(mut bound) => {
                if self.program == Program::Accepted {
                    match program::issue(&mut bound, &self.source, params).await {
                        Ok(command) => grants.push((COMMAND, command)),
                        Err(error) => tracing::warn!(%error, "Accepted program withheld"),
                    }
                }
                grants.push((GRANT, capnp_rpc::new_client(bound)));
            }
            Err(error) => {
                let cause = admission::AdmissionCause::resolve(admission::issuer_cause(&error));
                tracing::warn!(
                    cause = cause.identifier(),
                    %error,
                    "Installed source grant withheld"
                );
                // Authorized owner, unavailable grant: export the bounded
                // broken-capability convention instead of omitting the entry.
                grants.push((GRANT, admission::broken(admission::Grant::Source, cause)));
            }
        }
        match self.source.bind_wat(params).await {
            Ok(bound) => grants.push((WAT_GRANT, capnp_rpc::new_client(bound))),
            Err(error) => {
                let cause = admission::AdmissionCause::resolve(admission::issuer_cause(&error));
                tracing::warn!(
                    cause = cause.identifier(),
                    %error,
                    "Installed WAT grant withheld"
                );
                grants.push((WAT_GRANT, admission::broken(admission::Grant::Wat, cause)));
            }
        }
        if let Some(cid) = self.shell {
            match self.shell(params, cid).await {
                Ok(shell) => grants.push((shell::NAME, shell)),
                Err(error) => tracing::warn!(%error, "Signed shell withheld"),
            }
        }
        if let Program::Fixed(cid) = self.program {
            match self.command(params, cid).await {
                Ok(command) => grants.push((COMMAND, command)),
                Err(error) => tracing::warn!(%error, "Approved command withheld"),
            }
        }
        let _live = self
            .generation
            .live()
            .map_err(|_| capnp::Error::failed("retired policy".into()))?;
        let session = capnp_rpc::new_client(Session { base, grants });
        let mut out = r.get().init_decision().init_granted();
        out.reborrow().init_user_id().set_bytes(&user.to_bytes());
        out.set_session(session);
        Ok(())
    }
}

struct Session {
    base: membrane::Client,
    grants: Vec<(&'static str, executor::Client)>,
}

impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut r: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let reply = self.base.graft_request().send().promise.await?;
        let base = reply.get()?;
        let mut out = r.get();
        out.set_peer_id(base.get_peer_id()?);
        out.set_stat(base.get_stat()?);
        let mut extras = out.init_extras(self.grants.len() as u32);
        for (i, (name, client)) in self.grants.iter().enumerate() {
            let mut entry = extras.reborrow().get(i as u32);
            entry.set_name(*name);
            entry
                .init_cap()
                .set_as_capability(client.client.clone().hook);
        }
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
