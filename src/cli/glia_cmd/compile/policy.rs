//! Pair the development owner decision with the signed installed images.
//! No application binding is installed in a stock build or for a different
//! policy, boot kernel, or generation.
use super::*;
use authority::UserId;
use ww::{kernel::RuntimeInputs, launcher::issuance::ExecutionCeiling};

const POLICY: &str = "boot/auth.wasm";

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
    if let Err(error) = installed.select(approval, &recipient).await {
        tracing::warn!(%error, "Installed policy binding unavailable");
        return inputs;
    }
    let Some(images) = PATHS
        .iter()
        .map(|name| installed.image(name))
        .collect::<Option<Vec<_>>>()
    else {
        return inputs;
    };
    let installed = installed.clone();
    inputs.with_policy_binding(
        guard,
        ExecutionCeiling::images(images, Default::default()),
        move |guard, owner| {
            let source = SourcePolicy {
                installed: installed.clone(),
                guard,
                root,
                descriptor,
                recipient,
            };
            capnp_rpc::new_client(Development { source, owner })
        },
    )
}

struct Development {
    source: SourcePolicy,
    owner: auth_policy::Client,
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
        let session = match self.source.bind(params).await {
            Ok(bound) => capnp_rpc::new_client(Session { base, bound }),
            Err(error) => {
                // A failed set never escapes. Keep the policy's Stat grant.
                tracing::warn!(%error, "Installed source grant withheld");
                base
            }
        };
        let mut out = r.get().init_decision().init_granted();
        out.reborrow().init_user_id().set_bytes(&user.to_bytes());
        out.set_session(session);
        Ok(())
    }
}

struct Session {
    base: membrane::Client,
    bound: executor::Client,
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
        let mut entry = out.init_extras(1).get(0);
        entry.set_name(GRANT);
        entry
            .init_cap()
            .set_as_capability(self.bound.client.clone().hook);
        Ok(())
    }
}
