//! Native client for the authenticated installed Glia toolchain.

#[cfg(unix)]
mod descriptor;
#[cfg(unix)]
mod dispatch;

mod input;
mod output;

#[cfg(unix)]
#[allow(
    dead_code,
    reason = "private until a policy exports the supervised source Executor"
)]
mod compile;

#[cfg(unix)]
#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Compile Glia source to a WebAssembly component.
    Compile {
        #[command(flatten)]
        host: crate::auth_cmd::LocalHost,
        #[command(flatten)]
        source: input::Source,
    },
}

#[cfg(unix)]
impl Action {
    pub(super) async fn run(self) -> anyhow::Result<()> {
        match self {
            Self::Compile { host, source } => {
                dispatch::source(host, source.into(), compile::source).await
            }
        }
    }
}
