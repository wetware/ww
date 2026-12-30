//! Native command resolution and execution. Authority never comes from the operand.
mod execution;
#[cfg(unix)]
mod explicit;
#[cfg(any(unix, test))]
mod local;
#[cfg(unix)]
mod named;
#[cfg(unix)]
mod search;

#[cfg(unix)]
use std::io::{self, IsTerminal};
use std::process::ExitCode;

use crate::auth_cmd::LocalHost;
use anyhow::{ensure, Context, Result};

use execution::CommandIo;

#[derive(clap::Args)]
#[command(
    override_usage = "ww run [--host <HOST> | --port <PORT>] [--container] <SOURCE> [ARG]..."
)]
pub(super) struct RunArgs {
    /// Host selection for commands authenticated through the user Terminal.
    #[command(flatten)]
    pub(super) host: LocalHost,
    /// Run an authorized prepared linux/arm64 manifest (registry/repository@sha256:DIGEST).
    /// Requires native-cells. No pull. Optional command starts with an absolute path.
    #[arg(long)]
    pub container: bool,
    /// Host command name (searched through WW_PATH), local component, UnixFS path or CID, followed by Cell arguments.
    #[arg(required = true, num_args = 1.., trailing_var_arg = true, value_name = "SOURCE [ARG]...")]
    pub argv: Vec<String>,
}

impl RunArgs {
    #[cfg(unix)]
    fn container_manifest(&self) -> Result<Option<cid::Cid>> {
        if !self.container {
            return Ok(None);
        }
        #[cfg(not(native_cells))]
        anyhow::bail!("container execution is unavailable in this build");
        #[cfg(native_cells)]
        {
            let source = self.argv.first().context("missing container reference")?;
            let (_, digest) = native_oci::pinned(source)
                .context("--container requires registry/repository@sha256:MANIFEST")?;
            let image = native_oci::ContainerImage::from_digest(digest, "linux/arm64")?;
            Ok(Some(image.manifest()))
        }
    }

    fn is_named(&self) -> bool {
        self.argv
            .first()
            .is_some_and(|source| is_command_name(source))
    }

    #[cfg(unix)]
    pub(super) fn execute(self) -> Result<ExitCode> {
        let manifest = self.container_manifest()?;
        if let Some(source) = self.argv.first().filter(|_| manifest.is_none()) {
            // Reserve names, CIDs and UnixFS paths for ordinary resolution.
            // Only a classified local .glia source may open a compiler session.
            if let Ok(local @ local::LocalOperand::Glia(_)) = local::LocalOperand::classify(source)
            {
                return Ok(crate::glia_cmd::exit(
                    self.execute_local(local, crate::glia_cmd::compile_local),
                ));
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(tokio::task::LocalSet::new().run_until(async move {
            if manifest.is_none() && self.is_named() {
                self.run_named().await
            } else {
                self.run_explicit(manifest).await
            }
        }));
        // A command may finish without consuming terminal stdin. Tokio implements
        // stdin with a blocking read that can outlive its cancelled Future.
        runtime.shutdown_background();
        result
    }

    #[cfg(unix)]
    async fn run_named(self) -> Result<ExitCode> {
        let host = self.host.clone();
        let source = self
            .argv
            .first()
            .cloned()
            .context("missing command source")?;
        ensure!(is_command_name(&source), "invalid command name {source:?}");
        let path = search::from_env()?;
        ensure!(
            !matches!(path, search::SearchPath::Disabled),
            "launch denied: named command search is disabled by empty WW_PATH"
        );
        host.with_session(tokio::signal::ctrl_c(), async move |session| {
            let mut stdin = tokio::io::stdin();
            let mut stdout = tokio::io::stdout();
            let mut stderr = tokio::io::stderr();
            let terminal = io::stdout().is_terminal();
            let io = CommandIo {
                stdin: &mut stdin,
                stdout: &mut stdout,
                stderr: &mut stderr,
                terminal,
            };
            named::run(session, &source, self, io, path).await
        })
        .await
    }

    #[cfg(unix)]
    async fn run_explicit(self, manifest: Option<cid::Cid>) -> Result<ExitCode> {
        let host = self.host.clone();
        host.with_session(tokio::signal::ctrl_c(), async move |session| {
            let mut stdin = tokio::io::stdin();
            let mut stdout = tokio::io::stdout();
            let mut stderr = tokio::io::stderr();
            let terminal = io::stdout().is_terminal();
            let io = CommandIo {
                stdin: &mut stdin,
                stdout: &mut stdout,
                stderr: &mut stderr,
                terminal,
            };
            explicit::run(session, self, manifest, io).await
        })
        .await
    }

    #[cfg(not(unix))]
    pub(super) fn execute(self) -> Result<ExitCode> {
        anyhow::bail!("ww run requires the authenticated local user Terminal")
    }
}

fn is_command_name(source: &str) -> bool {
    !source.is_empty()
        && source.len() <= cell::mount::MAX_MOUNT_ARGUMENT_BYTES
        && source
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && ipfs::cid_identity::parse_cid(source).is_err()
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn named_run_accepts_local_port_before_source_and_keeps_guest_options() {
        use clap::Parser;
        let parse = |args: &[&str]| match crate::Cli::try_parse_from(args).unwrap().command {
            crate::Commands::Run(args) => args,
            _ => panic!("expected run"),
        };
        let args = parse(&[
            "ww",
            "run",
            "--port",
            "1234",
            "welcome",
            "--flag",
            "two words",
        ]);
        assert_eq!(args.host.port.get(), 1234);
        assert_eq!(args.argv, ["welcome", "--flag", "two words"]);
        let args = parse(&["ww", "run", "welcome", "--port", "1234"]);
        assert_eq!(args.host.port.get(), 2025);
        assert_eq!(args.argv, ["welcome", "--port", "1234"]);
        let args = parse(&["ww", "run", "welcome", "--container", "other"]);
        assert!(!args.container);
        assert_eq!(args.argv, ["welcome", "--container", "other"]);
    }

    #[test]
    fn container_refusal_precedes_local_glia_and_named_selection() {
        for source in ["hello.glia", "hello", "trial.invalid/image@sha256:bad"] {
            let args = super::RunArgs {
                host: super::LocalHost::default(),
                container: true,
                argv: vec![source.into()],
            };
            let error = args.execute().unwrap_err().to_string();
            #[cfg(native_cells)]
            assert!(error.contains("--container requires"), "{error}");
            #[cfg(not(native_cells))]
            assert!(
                error.contains("container execution is unavailable"),
                "{error}"
            );
        }
    }

    #[test]
    fn only_bare_names_select_host_commands() {
        assert!(super::is_command_name("welcome"));
        assert!(super::is_command_name("hello-world_2"));
        let cid = cell::routing_key::derive(b"welcome").to_string();
        for operand in [
            "",
            ".",
            "..",
            "./welcome",
            "welcome.wasm",
            "/bin/welcome",
            "sub/welcome",
            "/ipfs/x",
            "/ipns/x",
            &cid,
            &"a".repeat(cell::mount::MAX_MOUNT_ARGUMENT_BYTES + 1),
        ] {
            assert!(!super::is_command_name(operand), "{operand}");
        }
    }
}
