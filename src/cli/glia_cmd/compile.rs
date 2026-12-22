//! Application-side source binding. No access to a bootstrap Runtime.
//! Only the selected user policy receives an issuance offer.
use crate::installation::startup::selection::{Approval, Generation, Installed};
use anyhow::{ensure, Context, Result};
use authority::EpochGuard;
use cid::Cid;
use ed25519_dalek::VerifyingKey;
use std::{rc::Rc, sync::Arc};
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
    installed: Arc<Installed>,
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

// Stage under the login's existing aggregate grant, byte and fuel ceilings.
// The issuer binds these pending Executors to the committed user.
async fn stage_image(
    generation: &Generation,
    offer: &ww::system_capnp::execution_offer::Client,
    bytes: Vec<u8>,
) -> Result<Tool> {
    let expected = cell::routing_key::derive(&bytes);
    let mut request = offer.executor_request();
    request.get().set_wasm(&bytes);
    request.get().init_lifetime().set_restrict_to(FUEL);
    drop(bytes);
    let client = generation
        .until_retired(async { Ok(request.send().promise.await?.get()?.get_executor()?) })
        .await?;
    Ok(Tool { client, expected })
}

impl SourcePolicy {
    // Expose only the constrained composition to the granting policy.
    async fn bind(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
    ) -> Result<binding::Bound> {
        Ok(binding::Bound(
            Rc::new(self.stage(params).await?),
            Default::default(),
        ))
    }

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
        let stage = async |bytes| stage_image(&generation, &offer, bytes).await;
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

impl Tool {
    async fn verify(&self, generation: &Generation) -> Result<()> {
        generation
            .until_retired(async {
                let response = self.client.bytecode_cid_request().send().promise.await?;
                let id = response.get()?;
                ensure!(
                    id.get_supports_piped_stderr()
                        && id.get_cid()?.to_str()? == self.expected.to_string(),
                    "unexpected installed Executor"
                );
                Ok(())
            })
            .await
    }
}

impl Tools {
    // All three are pending during authorize. Check only on first use
    // after user commitment and before any launch.
    async fn verify(&self) -> Result<()> {
        for tool in [&self.driver, &self.frontend, &self.assembler] {
            tool.verify(&self.generation).await?;
        }
        Ok(())
    }
}

mod binding;
pub(crate) mod policy;
mod program;

const SOURCE_LIMIT: usize = 1 << 20;
const DIAGNOSTICS: usize = 16 * 1024;
const CHUNK: usize = 16 * 1024;

async fn transfer(
    owner: &ww::system_capnp::process::Client,
    input: &[u8],
    diagnostics: &mut Vec<u8>,
) -> Result<(i32, Vec<u8>)> {
    async fn drain(
        stream: ww::system_capnp::byte_stream::Client,
        bytes: &mut Vec<u8>,
        limit: usize,
    ) -> Result<()> {
        let mut total = 0;
        loop {
            let mut request = stream.read_request();
            request.get().set_max_bytes(CHUNK as u32);
            let reply = request.send().promise.await?;
            let data = reply.get()?.get_data()?;
            if data.is_empty() {
                return Ok(());
            }
            total += data.len();
            ensure!(
                data.len() <= CHUNK && total <= cell::sched::MAX_COMPONENT_BYTES,
                "invalid stage output length"
            );
            bytes.extend_from_slice(&data[..data.len().min(limit - bytes.len())]);
        }
    }
    let stdin = owner.stdin_request().send().pipeline.get_stream();
    let stdout = owner.stdout_request().send().pipeline.get_stream();
    let stderr = owner.stderr_request().send().pipeline.get_stream();
    let mut bytes = Vec::new();
    let write = async {
        for part in input.chunks(CHUNK) {
            let mut request = stdin.write_request();
            request.get().set_data(part);
            request.send().promise.await?;
        }
        stdin.close_request().send().promise.await?;
        Result::<()>::Ok(())
    };
    let wait = async {
        Ok(owner
            .wait_request()
            .send()
            .promise
            .await?
            .get()?
            .get_exit_code())
    };
    let ((), (), (), code) = tokio::try_join!(
        write,
        drain(stdout, &mut bytes, cell::sched::MAX_COMPONENT_BYTES),
        drain(stderr, diagnostics, DIAGNOSTICS + 1),
        wait
    )?;
    Ok((code, bytes))
}

use super::dispatch::Cleanup;
use crate::auth_cmd::Interrupt;
use std::time::Duration;
use ww::system_capnp::{membrane, process};

const GRANT: &str = "glia.source";
pub(super) struct Accepted(Vec<u8>);
impl super::output::AcceptedArtifact for Accepted {
    fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}
type Report = super::dispatch::Report<Accepted>;

pub(super) async fn source(
    grant: membrane::graft_results::Reader<'_>,
    input: Vec<u8>,
    interrupt: Interrupt<'_>,
) -> Report {
    let mut report = Report {
        result: Err(anyhow::anyhow!("source compilation denied")),
        diagnostics: Vec::new(),
        truncated: false,
        stage: "driver",
        exit: None,
        cleanup: Cleanup::NotDispatched,
    };
    report.result = invoke(grant, input, interrupt, &mut report).await;
    report.truncated = report.diagnostics.len() > DIAGNOSTICS;
    report.diagnostics.truncate(DIAGNOSTICS);
    report
}

async fn invoke(
    grant: membrane::graft_results::Reader<'_>,
    input: Vec<u8>,
    mut interrupt: Interrupt<'_>,
    report: &mut Report,
) -> Result<Accepted> {
    ensure!(input.len() <= SOURCE_LIMIT, "source exceeds 1 MiB");
    let extras = grant.get_extras()?;
    let mut found = None;
    for entry in extras.iter() {
        if entry.get_name()?.to_str()? == GRANT {
            ensure!(found.is_none(), "ambiguous installed source grant");
            found = Some(entry.get_cap().get_as_capability::<executor::Client>()?);
        }
    }
    let executor = found.context("session lacks installed source grant")?;
    let mut request = executor.spawn_request();
    request.get().set_pipe_stderr(true);
    let mut args = request.get().init_args(2);
    args.set(0, "command-driver");
    args.set(1, "source");
    if futures::FutureExt::now_or_never(interrupt.as_mut()).is_some() {
        anyhow::bail!("compilation interrupted");
    }
    report.cleanup = Cleanup::Unconfirmed;
    let sent = request.send().promise;
    let reply = async move { Ok(sent.await?.get()?.get_process()?) };
    tokio::pin!(reply);
    let owner = tokio::select! {
        biased;
        _=interrupt.as_mut()=>return interrupt_build(reply,report).await,
        result=&mut reply=>result?,
    };
    let result = tokio::select! {
        biased;
        _=interrupt.as_mut()=>None,
        result=transfer(&owner,&input,&mut report.diagnostics)=>Some(result),
    };
    let Some(Ok((code, bytes))) = result else {
        return interrupt_build(std::future::ready(Ok(owner)), report).await;
    };
    report.exit = Some(code);
    report.cleanup = Cleanup::Confirmed;
    ensure!(code == 0 && !bytes.is_empty(), "source compilation failed");
    Ok(Accepted(bytes))
}

async fn interrupt_build(
    owner: impl std::future::Future<Output = Result<process::Client>>,
    report: &mut Report,
) -> Result<Accepted> {
    let cleanup = async {
        let owner = owner.await?;
        let kill = owner.kill_request().send().promise;
        let mut wait = owner.wait_request().send().promise;
        let response = tokio::select! {_=kill=>wait.await, response=&mut wait=>response}?;
        Result::<_>::Ok(response.get()?.get_exit_code())
    };
    if let Ok(Ok(code)) = tokio::time::timeout(Duration::from_secs(5), cleanup).await {
        report.exit = Some(code);
        report.cleanup = Cleanup::Confirmed;
    }
    anyhow::bail!("source compilation interrupted or transfer failed")
}

#[cfg(test)]
mod tests;
