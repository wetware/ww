//! Application-side source binding. No access to a bootstrap Runtime.
//! Only the selected user policy receives an issuance offer.
use crate::installation::startup::selection::{Approval, Generation, Installed};
use anyhow::{ensure, Context, Result};
use authority::EpochGuard;
use cid::Cid;
use ed25519_dalek::VerifyingKey;
use std::rc::Rc;
use tokio::sync::Semaphore;
use ww::system_capnp::{auth_policy, executor};

const PATHS: [&str; 3] = [
    "bin/glia/driver.wasm",
    "bin/glia/frontend.wasm",
    "bin/glia/assembler.wasm",
];
const FUEL: u64 = 10_000_000_000;

// Selection is sequential. Avoid multiplying the Composer inspection
// allowance with overlapping logins, including during replacement.
static ACQUISITION: Semaphore = Semaphore::const_new(1);

/// One explicit grant, scoped to source and all three roles. No WAT or
/// generated-command grant follows. Only trusted policy configuration can
/// construct this value. Never populate it from a client-supplied locator.
struct SourcePolicy {
    installed: Rc<Installed>,
    guard: EpochGuard,
    descriptor: Cid,
    root: Cid,
    recipient: VerifyingKey,
}

struct Tool {
    client: executor::Client,
    expected: Cid,
}

struct Tools {
    generation: Generation,
    driver: Tool,
    frontend: Tool,
    assembler: Tool,
}

impl SourcePolicy {
    /// Called within AuthPolicy.authorize. Terminal supplies both the
    /// verified credential and offer. It seals that offer before commitment.
    async fn stage(&self, params: auth_policy::authorize_params::Reader<'_>) -> Result<Tools> {
        ensure!(params.has_execution(), "execution withheld");
        let verified = VerifyingKey::from_bytes(params.get_verifying_key()?.try_into()?)?;
        ensure!(
            verified == self.recipient && !verified.is_weak(),
            "source grant denied"
        );
        let offer = params.get_execution()?;
        let _slot = ACQUISITION.try_acquire().context("image selection busy")?;
        let selected = self
            .installed
            .select(
                Approval {
                    guard: &self.guard,
                    root: self.root,
                    descriptor: self.descriptor,
                    recipient: self.recipient,
                    paths: PATHS,
                },
                &verified,
            )
            .await?;
        let generation = selected.generation;
        let stage = async |bytes: Vec<u8>| -> Result<Tool> {
            let expected = cell::routing_key::derive(&bytes);
            let mut request = offer.executor_request();
            request.get().set_wasm(&bytes);
            request.get().init_lifetime().set_restrict_to(FUEL);
            drop(bytes);
            let client = generation
                .until_retired(async { Ok(request.send().promise.await?.get()?.get_executor()?) })
                .await?;
            Ok(Tool { client, expected })
        };
        let [driver, frontend, assembler] = selected.images;
        let driver = stage(driver).await?;
        let frontend = stage(frontend).await?;
        let assembler = stage(assembler).await?;
        generation.live()?;
        Ok(Tools {
            generation,
            driver,
            frontend,
            assembler,
        })
    }
}

impl Tools {
    // All three are pending during authorize. Check only on first use
    // after user commitment and before any launch.
    async fn verify(&self) -> Result<()> {
        for tool in [&self.driver, &self.frontend, &self.assembler] {
            self.generation
                .until_retired(async {
                    let response = tool.client.bytecode_cid_request().send().promise.await?;
                    let id = response.get()?;
                    ensure!(
                        id.get_supports_piped_stderr()
                            && id.get_cid()?.to_str()? == tool.expected.to_string(),
                        "unexpected installed Executor"
                    );
                    Ok(())
                })
                .await?;
        }
        Ok(())
    }
}
