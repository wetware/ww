//! Application-side source binding. No access to a bootstrap Runtime.
//! Only the selected user policy receives an issuance offer.
use crate::installation::startup::selection::{Approval, Generation, Installed};
use anyhow::{ensure, Context, Result};
use authority::EpochGuard;
use cid::Cid;
use ed25519_dalek::VerifyingKey;
use glia_geometry::{escape_char, is_escaped};
use std::{rc::Rc, sync::Arc};
use tokio::sync::Semaphore;
use unicode_segmentation::UnicodeSegmentation;
use ww::system_capnp::{auth_policy, executor};

/// Compilation mode and its distinct installed grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Source,
    Wat,
}

impl Mode {
    pub(super) const fn grant(self) -> admission::Grant {
        match self {
            Self::Source => admission::Grant::Source,
            Self::Wat => admission::Grant::Wat,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Wat => "WAT",
        }
    }

    pub(super) const fn input_limit(self) -> usize {
        match self {
            Self::Source => SOURCE_LIMIT,
            Self::Wat => cell::sched::MAX_COMPONENT_BYTES,
        }
    }

    pub(super) const fn driver_args(self) -> &'static [&'static str] {
        match self {
            Self::Source => &["command-driver", "source"],
            Self::Wat => &["command-driver", "wat"],
        }
    }

    pub(super) const fn roles(self) -> usize {
        match self {
            Self::Source => 3,
            Self::Wat => 2,
        }
    }
}

const PATHS: [&str; 3] = [
    admission::ToolRole::Driver.path(),
    admission::ToolRole::Frontend.path(),
    admission::ToolRole::Assembler.path(),
];
const WAT_PATHS: [&str; 2] = [
    admission::ToolRole::Driver.path(),
    admission::ToolRole::Assembler.path(),
];
const FUEL: u64 = 10_000_000_000;
pub(super) const STDLIB_ENV: &str = "WW_GLIA_STDLIB";

// Selection is sequential. Avoid multiplying the Composer inspection
// allowance with overlapping logins, including during replacement.
static ACQUISITION: Semaphore = Semaphore::const_new(1);

/// One explicit grant, scoped to source and all three roles, or to WAT and only
/// its driver and assembler. No execution or generated-command grant follows.
/// Only trusted policy configuration can construct this value. Never populate
/// it from a client-supplied locator.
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
    mode: Mode,
    driver: Tool,
    frontend: Option<Tool>,
    assembler: Tool,
    library: Option<Cid>,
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
        self.bind_mode(params, Mode::Source).await
    }

    async fn bind_wat(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
    ) -> Result<binding::Bound> {
        self.bind_mode(params, Mode::Wat).await
    }

    async fn bind_mode(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
        mode: Mode,
    ) -> Result<binding::Bound> {
        Ok(binding::Bound(
            Rc::new(self.stage(params, mode).await?),
            Default::default(),
        ))
    }

    /// Called within AuthPolicy.authorize. Terminal supplies both the
    /// verified credential and offer. It seals that offer before commitment.
    async fn stage(
        &self,
        params: auth_policy::authorize_params::Reader<'_>,
        mode: Mode,
    ) -> Result<Tools> {
        ensure!(params.has_execution(), "execution withheld");
        let verified = VerifyingKey::from_bytes(params.get_verifying_key()?.try_into()?)?;
        ensure!(
            verified == self.recipient && !verified.is_weak(),
            "{} grant denied",
            mode.label()
        );
        let offer = params.get_execution()?;
        let _slot = ACQUISITION.try_acquire().context("image selection busy")?;
        match mode {
            Mode::Source => {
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
                let library = self
                    .installed
                    .standard_library_directory(&generation)
                    .await?;
                let stage = async |bytes| stage_image(&generation, &offer, bytes).await;
                let [driver, frontend, assembler] = selected.images;
                let driver = stage(driver).await?;
                let frontend = stage(frontend).await?;
                let assembler = stage(assembler).await?;
                generation.live()?;
                Ok(Tools {
                    generation,
                    mode,
                    driver,
                    frontend: Some(frontend),
                    assembler,
                    library,
                })
            }
            Mode::Wat => {
                let selected = self
                    .installed
                    .select(
                        Approval {
                            guard: &self.guard,
                            root: self.root,
                            descriptor: self.descriptor,
                            recipient: self.recipient,
                            paths: WAT_PATHS,
                        },
                        &verified,
                    )
                    .await?;
                let generation = selected.generation;
                let stage = async |bytes| stage_image(&generation, &offer, bytes).await;
                let [driver, assembler] = selected.images;
                let driver = stage(driver).await?;
                let assembler = stage(assembler).await?;
                generation.live()?;
                Ok(Tools {
                    generation,
                    mode,
                    driver,
                    frontend: None,
                    assembler,
                    library: None,
                })
            }
        }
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
    // Pending during authorize. Check only on first use after user commitment
    // and before any launch. WAT never verifies or dispatches a frontend.
    async fn verify(&self) -> Result<()> {
        self.driver.verify(&self.generation).await?;
        if self.mode == Mode::Source {
            if let Some(frontend) = &self.frontend {
                frontend.verify(&self.generation).await?;
            }
        }
        self.assembler.verify(&self.generation).await?;
        Ok(())
    }
}

mod admission;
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

use super::dispatch::{Cleanup, BEFORE_DRIVER, UNCONFIRMED_DRIVER};
use crate::auth_cmd::Interrupt;
use std::time::Duration;
use ww::system_capnp::{membrane, process};

const GRANT: &str = "glia.source";
const WAT_GRANT: &str = "glia.wat";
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
    compile_mode(Mode::Source, grant, input, interrupt).await
}

pub(super) async fn wat(
    grant: membrane::graft_results::Reader<'_>,
    input: Vec<u8>,
    interrupt: Interrupt<'_>,
) -> Report {
    compile_mode(Mode::Wat, grant, input, interrupt).await
}

async fn compile_mode(
    mode: Mode,
    grant: membrane::graft_results::Reader<'_>,
    input: Vec<u8>,
    interrupt: Interrupt<'_>,
) -> Report {
    let mut report = Report {
        result: Err(anyhow::anyhow!("{} compilation denied", mode.label())),
        diagnostics: Vec::new(),
        truncated: false,
        stage: BEFORE_DRIVER,
        exit: None,
        cleanup: Cleanup::NotDispatched,
    };
    report.result = invoke(mode, grant, input, interrupt, &mut report).await;
    report.truncated = report.diagnostics.len() > DIAGNOSTICS;
    report.diagnostics.truncate(DIAGNOSTICS);
    report
}

/// Hard byte bounds for opaque failed-prose presentation.
///
/// `DIAGNOSTIC_DISPLAY_LIMIT` counts the final rendered bytes including the
/// truncation marker. `DIAGNOSTIC_INSPECT_LIMIT` independently bounds how many
/// UTF-8 bytes of source prose are inspected, so oversized errors or clusters
/// cannot cause proportional scanning or allocation.
const DIAGNOSTIC_DISPLAY_LIMIT: usize = 1024;
const DIAGNOSTIC_INSPECT_LIMIT: usize = 4 * 1024;
const DIAGNOSTIC_TRUNCATED: &str = " [truncated]";

/// Sanitize policy-authored opaque diagnostic prose into one bounded line.
///
/// Reuses the neutral `glia-geometry` terminal escaping set, preserves
/// printable Unicode, escapes controls, bidi/BOM and U+2028/U+2029 as ASCII,
/// and truncates on a complete grapheme and whole-escape boundary with one
/// marker. Inspection reads at most `DIAGNOSTIC_INSPECT_LIMIT` bytes without
/// trimming or scanning the full input; a trailing cluster cut by that window
/// is omitted rather than emitted partially. Absent, empty or whitespace-only
/// inspected prose yields `None`.
fn sanitize_diagnostic(text: &str) -> Option<String> {
    let inspect_truncated = text.len() > DIAGNOSTIC_INSPECT_LIMIT;
    let prefix = if inspect_truncated {
        &text[..text.floor_char_boundary(DIAGNOSTIC_INSPECT_LIMIT)]
    } else {
        text
    };
    if !prefix.chars().any(|ch| !ch.is_whitespace()) {
        return None;
    }
    let content_limit = DIAGNOSTIC_DISPLAY_LIMIT.saturating_sub(DIAGNOSTIC_TRUNCATED.len());
    let mut out = String::with_capacity(DIAGNOSTIC_DISPLAY_LIMIT.min(prefix.len()));
    let mut truncated = inspect_truncated;
    let mut graphemes = prefix.graphemes(true).peekable();
    while let Some(grapheme) = graphemes.next() {
        // A cluster touching the end of a truncated inspection prefix may
        // continue in uninspected input. Omit it instead of emitting a partial
        // grapheme or escape.
        if inspect_truncated && graphemes.peek().is_none() {
            truncated = true;
            break;
        }
        let remaining = content_limit.saturating_sub(out.len());
        let fits = grapheme.chars().try_fold(0usize, |used, ch| {
            let add = if is_escaped(ch) {
                escape_char(ch).len()
            } else {
                ch.len_utf8()
            };
            used.checked_add(add).filter(|next| *next <= remaining)
        });
        if fits.is_none() {
            truncated = true;
            break;
        }
        for ch in grapheme.chars() {
            if is_escaped(ch) {
                out.push_str(&escape_char(ch));
            } else {
                out.push(ch);
            }
        }
    }
    if truncated && !out.contains("[truncated]") {
        out.push_str(DIAGNOSTIC_TRUNCATED);
    }
    (!out.is_empty()).then_some(out)
}

/// Present a capability failure without the RPC library's transport wrapper.
///
/// Failed prose is opaque display text: it is sanitized and bounded, never
/// matched to reconstruct a cause and never used as admission, dispatch or
/// lifecycle evidence. Only absent, empty, whitespace-only or otherwise
/// undisplayable prose falls back to the exact generic denial. Structured
/// call-guard and RPC classes map to fixed safe phrases.
#[cfg(test)]
fn present_failure(error: capnp::Error) -> anyhow::Error {
    present_failure_for(admission::Grant::Source, error)
}

fn present_failure_for(grant: admission::Grant, error: capnp::Error) -> anyhow::Error {
    if let Some(code) = authority::call_failure_code(&error) {
        return match code {
            authority::CallFailureCode::PermissionDenied => match grant {
                admission::Grant::Source => anyhow::anyhow!("Source access was denied."),
                admission::Grant::Wat => anyhow::anyhow!("WAT access was denied."),
            },
            authority::CallFailureCode::TargetRevoked => {
                anyhow::anyhow!("The {} grant was revoked.", grant.label())
            }
            authority::CallFailureCode::StaleEpoch => {
                anyhow::anyhow!("The {} session was retired.", grant.label())
            }
        };
    }
    let reason = error
        .extra
        .strip_prefix("remote exception: ")
        .unwrap_or(&error.extra);
    match error.kind {
        capnp::ErrorKind::Failed => match sanitize_diagnostic(reason) {
            Some(diagnostic) => anyhow::anyhow!("{diagnostic}"),
            None => anyhow::anyhow!(
                "{}",
                admission::message_for(grant, admission::AdmissionCause::Unavailable)
            ),
        },
        capnp::ErrorKind::Overloaded => anyhow::anyhow!("The compiler is busy."),
        capnp::ErrorKind::Disconnected => {
            anyhow::anyhow!("Lost connection while starting the compiler.")
        }
        capnp::ErrorKind::Unimplemented => {
            anyhow::anyhow!(
                "The installed compiler does not support {} compilation.",
                grant.label()
            )
        }
        _ => anyhow::anyhow!("An unexpected error occurred while starting the compiler."),
    }
}

async fn invoke(
    mode: Mode,
    grant: membrane::graft_results::Reader<'_>,
    input: Vec<u8>,
    mut interrupt: Interrupt<'_>,
    report: &mut Report,
) -> Result<Accepted> {
    ensure!(
        input.len() <= mode.input_limit(),
        "{}",
        match mode {
            Mode::Source => "source exceeds 1 MiB".to_owned(),
            Mode::Wat => format!("WAT exceeds {} bytes", cell::sched::MAX_COMPONENT_BYTES),
        }
    );
    let grant_name = mode.grant().name();
    let extras = grant.get_extras()?;
    let mut found = None;
    for entry in extras.iter() {
        if entry.get_name()?.to_str()? == grant_name {
            ensure!(
                found.is_none(),
                "ambiguous installed {} grant",
                mode.label()
            );
            found = Some(entry.get_cap().get_as_capability::<executor::Client>()?);
        }
    }
    let Some(executor) = found else {
        // No grant capability was issued (for example the stock owner policy
        // or an unauthorized policy). Absence is not issuer evidence, so the
        // generic denial is preserved exactly and dispatch never starts.
        return Err(admission::denial_for(
            mode.grant(),
            admission::AdmissionCause::resolve(None),
        ));
    };
    let mut request = executor.spawn_request();
    request.get().set_pipe_stderr(true);
    let driver_args = mode.driver_args();
    let mut args = request.get().init_args(2);
    args.set(0, driver_args[0]);
    args.set(1, driver_args[1]);
    if futures::FutureExt::now_or_never(interrupt.as_mut()).is_some() {
        anyhow::bail!("compilation interrupted");
    }
    report.cleanup = Cleanup::Unconfirmed;
    // A spawn request has been issued. Until a Process is obtained, the
    // client cannot establish whether the driver started.
    report.stage = UNCONFIRMED_DRIVER;
    let selected_grant = mode.grant();
    let sent = request.send().promise;
    let reply = async move {
        let response = sent
            .await
            .map_err(|error| present_failure_for(selected_grant, error))?;
        let result = response
            .get()
            .map_err(|error| present_failure_for(selected_grant, error))?;
        result
            .get_process()
            .map_err(|error| present_failure_for(selected_grant, error))
    };
    tokio::pin!(reply);
    let owner = tokio::select! {
        biased;
        _=interrupt.as_mut()=>return interrupt_build(mode, reply, report).await,
        result=&mut reply=>result?,
    };
    report.stage = "driver";
    let result = tokio::select! {
        biased;
        _=interrupt.as_mut()=>None,
        result=transfer(&owner,&input,&mut report.diagnostics)=>Some(result),
    };
    let Some(Ok((code, bytes))) = result else {
        return interrupt_build(mode, std::future::ready(Ok(owner)), report).await;
    };
    report.exit = Some(code);
    report.cleanup = Cleanup::Confirmed;
    ensure!(
        code == 0 && !bytes.is_empty(),
        "{} compilation failed",
        mode.label()
    );
    Ok(Accepted(bytes))
}

async fn interrupt_build(
    mode: Mode,
    owner: impl std::future::Future<Output = Result<process::Client>>,
    report: &mut Report,
) -> Result<Accepted> {
    let reached = std::cell::Cell::new(false);
    let cleanup = async {
        let owner = owner.await?;
        reached.set(true);
        let kill = owner.kill_request().send().promise;
        let mut wait = owner.wait_request().send().promise;
        let response = tokio::select! {_=kill=>wait.await, response=&mut wait=>response}?;
        Result::<_>::Ok(response.get()?.get_exit_code())
    };
    let outcome = tokio::time::timeout(Duration::from_secs(5), cleanup).await;
    if reached.get() {
        report.stage = "driver";
    }
    if let Ok(Ok(code)) = outcome {
        report.exit = Some(code);
        report.cleanup = Cleanup::Confirmed;
    }
    anyhow::bail!(
        "{} compilation interrupted or transfer failed",
        mode.label()
    )
}

#[cfg(test)]
mod tests;
