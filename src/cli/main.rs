use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use authority::Epoch;
use clap::{Parser, Subcommand};
use ed25519_dalek::VerifyingKey;
use std::path::{Path, PathBuf};
use tokio::sync::watch;

use libp2p::Multiaddr;

mod auth_cmd;
mod client_transport;
mod compilation_cache;
mod daemon_cmd;
mod doctor_cmd;
mod glia_cmd;
mod image_cmd;
mod installation;
mod ns_cmd;
mod p3_toolchain;
#[cfg(native_pull)]
mod pull_cmd;
mod run_cmd;
mod upgrade_cmd;

use ww::cell::image;
use ww::host;
use ww::ipfs;
use ww::rpc::http_client::{HttpDialGrant, HttpDialGrants};

fn color_allowed() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

fn update_heading(heading: &str, check: bool, changed: bool, terminal: bool, bold: bool) -> String {
    if !terminal {
        return heading.to_owned();
    }
    let marker = if !changed {
        ""
    } else if check {
        "◇ "
    } else {
        "✓ "
    };
    if bold {
        format!("\x1b[1m{marker}{heading}\x1b[0m")
    } else {
        format!("{marker}{heading}")
    }
}

/// Return the configured local admin listener, or `None` for the explicit
/// opt-out sentinel. Keep this normalization separate from socket parsing so
/// CLI and environment input share one tested disable path.
fn admin_listen_addr(value: String) -> Option<String> {
    (!value.trim().eq_ignore_ascii_case("off")).then_some(value)
}

fn service_exit_error(exit: Option<ww::services::ServiceExit>) -> anyhow::Error {
    match exit {
        Some(exit) => anyhow::anyhow!(
            "supervised service '{}' exited: {}",
            exit.name,
            exit.error
                .as_deref()
                .unwrap_or("service stopped unexpectedly")
        ),
        None => anyhow::anyhow!("service supervision channel closed"),
    }
}

#[derive(Parser)]
#[command(name = "ww")]
#[command(about = "Agentic OS for autonomous programs that coordinate across trust boundaries.")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(clap::Args, Clone, Debug)]
struct BootArgs {
    /// Opt in to one trusted prepared workload (private absolute JSON path).
    #[cfg(native_cells)]
    #[arg(long, value_name = "PATH")]
    native_profile: Option<PathBuf>,

    /// Ordered source[:/guest/target] overlays above the selected root.
    #[arg(value_name = "MOUNT")]
    mounts: Vec<String>,

    /// Installed FHS directory, used as the root when no alternative is selected.
    /// Defaults to $HOME/.ww/fhs. Must be an absolute path or ~/path.
    #[arg(long, env = "WW_FHS_ROOT", value_name = "PATH")]
    fhs_root: Option<PathBuf>,

    /// Select a complete immutable UnixFS image as the root.
    #[arg(long, value_name = "CID")]
    root_cid: Option<cid::Cid>,

    /// Host-only roots whose `etc/ns` directories configure namespace layers.
    #[arg(long, value_name = "PATH", hide = true)]
    namespace_root: Vec<PathBuf>,

    /// libp2p listen multiaddr. Repeatable; comma-separated via WW_LISTEN.
    /// Defaults to TCP and QUIC on both IPv4 and IPv6 at port 2025.
    /// Every requested address must bind successfully — bind failures are
    /// hard errors. Pass an explicit subset to opt out of e.g. IPv6 or QUIC.
    #[arg(
        long = "listen",
        value_name = "MULTIADDR",
        env = "WW_LISTEN",
        value_delimiter = ','
    )]
    listen: Vec<Multiaddr>,

    /// Enable WASM debug info for guest processes
    #[arg(long)]
    wasm_debug: bool,

    /// Path to an Ed25519 identity file (host-side only; not a guest mount).
    /// Works well with direnv: `export WW_IDENTITY=~/.ww/identity` in .envrc.
    #[arg(long, env = "WW_IDENTITY", value_name = "PATH")]
    identity: Option<String>,

    /// Allow ephemeral identity (insecure). By default, `ww boot` requires
    /// a persistent identity file so auth-dependent shell/network flows can
    /// rely on stable signing keys across restarts.
    #[arg(long)]
    insecure_ephemeral: bool,

    /// Atom contract address (hex, 0x-prefixed). Enables authoritative
    /// deployment following and authority revocation on head changes.
    #[arg(long, conflicts_with = "ipns_stem", requires = "chain_id")]
    stem: Option<String>,

    /// IPNS name to follow as the authoritative deployment Stem.
    #[arg(long, value_name = "IPNS_NAME", conflicts_with = "stem")]
    ipns_stem: Option<String>,

    /// HTTP Routing V1 Gateway listener used for raw IPNS records.
    /// Kubo 0.33 requires Gateway.ExposeRoutingAPI=true.
    #[arg(
        long,
        default_value = "http://localhost:8080",
        env = "IPFS_ROUTING_API"
    )]
    ipns_routing_url: String,

    /// Trusted Ethereum JSON-RPC endpoint. Remote endpoints require HTTPS.
    #[arg(long, default_value = "http://127.0.0.1:8545")]
    rpc_url: String,

    /// WebSocket JSON-RPC URL for advisory pre-finality Atom events.
    #[arg(long, default_value = "ws://127.0.0.1:8545")]
    ws_url: String,

    /// Expected Ethereum chain ID (decimal). Required with --stem.
    #[arg(long, requires = "stem")]
    chain_id: Option<u64>,

    // Older daemon definitions include this flag even without an Atom Stem.
    #[arg(long, hide = true, conflicts_with = "stem")]
    confirmation_depth: Option<u64>,

    /// Number of executor worker threads for cell scheduling.
    /// Each worker runs its own single-threaded tokio runtime.
    /// 0 = auto-detect (one per CPU core). NOTE: auto-detect reads the
    /// node's core count, NOT the cgroup CPU quota, so under a k8s CPU
    /// limit it over-subscribes during the compile-heavy boot window
    /// (measured self-contention). Pin this to match the CPU budget on
    /// constrained hosts; WW_EXECUTOR_THREADS sets it from the environment
    /// (parity with WW_COMPILE_WORKERS) so the deploy manifest can carry it
    /// next to the CPU limit.
    #[arg(long, default_value = "0", env = "WW_EXECUTOR_THREADS")]
    executor_threads: usize,

    /// IPv4 multicast discovery endpoint, or "off" to disable stock discovery.
    /// Overrides WW_DISCOVER when the effective FHS includes discovery; the
    /// default is 228.8.8.8:8822. Values are validated only when the component
    /// is present so absence and whiteout masking disable before parsing.
    #[arg(long, value_name = "ADDR")]
    discover: Option<String>,

    /// Enable the WAGI HTTP server on the given address.
    /// Example: --http-listen 127.0.0.1:8080
    #[arg(long, value_name = "ADDR")]
    http_listen: Option<String>,

    /// Grant outbound HTTP to a DNS name, IP, CIDR, '*.example.com', or '*'.
    /// Wildcards permit public addresses only. Exact names can resolve to internal
    /// services. Each grant accepts an optional port. Repeat for more destinations.
    #[arg(long, value_name = "GRANT")]
    http_dial: Vec<HttpDialGrant>,

    /// Runtime cache policy for `Runtime.load()`.
    /// "shared" (default): same WASM bytes → same Executor server.
    /// "isolated": always create a fresh Executor server.
    #[arg(long, default_value = "shared", env = "WW_RUNTIME_CACHE_POLICY")]
    runtime_cache_policy: String,

    /// Local HTTP admin endpoint. Serves GET /healthz, GET /readyz,
    /// GET /version, GET /metrics, GET /host/id, and GET /host/addrs.
    /// Defaults to localhost only; pass `--with-http-admin off` to
    /// disable it.
    #[arg(
        long,
        value_name = "ADDR",
        default_value = "127.0.0.1:2026",
        env = "WW_HTTP_ADMIN"
    )]
    with_http_admin: String,

    /// IPFS HTTP API endpoint
    #[arg(long, default_value = "http://localhost:5001", env = "IPFS_API")]
    ipfs_url: String,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Commands {
    /// Validate or materialize composed images, or upgrade the installed FHS.
    Image {
        #[command(subcommand)]
        action: image_cmd::ImageAction,
    },
    /// Initialize a new typed cell guest project.
    ///
    /// Scaffolds a complete Rust project for a Wetware guest with
    /// Cap'n Proto schema and build script.
    Init {
        /// Project name (e.g., 'oracle', 'greeter')
        #[arg(value_name = "NAME")]
        name: String,
    },

    /// Build a guest project, placing artifacts in bin/.
    ///
    /// Compiles a Rust project targeting native wasm32-wasip3 and copies the
    /// artifact into the project's image tree at bin/<directory-name>.wasm.
    ///
    /// Expects Cargo.toml at the root of <path>.
    Build {
        /// Path to the wetware environment (default: current directory)
        #[arg(default_value = ".", value_name = "PATH")]
        path: PathBuf,
    },

    /// Boot a Wetware node in the foreground.
    ///
    /// Mount sources use source[:/guest/target], applied in argument order.
    /// Local files require an explicit target; root sources must be directories.
    /// Local sources require ./, /, or ~/; no implicit current-directory mount.
    ///
    /// Examples:
    ///   ww boot .
    ///   ww boot ./images/app ./config:/etc/myapp
    ///   ww boot ./kernel.wasm:/boot/kernel.wasm
    ///   ww boot /ipfs/<directory-cid>
    Boot(BootArgs),

    /// Authenticate to the local Host through its user Terminal.
    Auth {
        #[command(subcommand)]
        action: auth_cmd::AuthAction,
    },

    /// Show the selected Host's listen addresses and connected peer count.
    Stat(auth_cmd::LocalHost),

    /// Compile Glia programs or start an interactive shell.
    #[cfg(unix)]
    Glia {
        #[command(subcommand)]
        action: glia_cmd::Action,
    },

    /// Run a command Cell using a provisioned Executor on a running Host.
    ///
    /// A bare name selects a Host command. A local `.glia` path compiles with
    /// the selected Host's toolchain and runs the accepted bytes. Any other operand
    /// (component path, UnixFS path or CID) resolves as a component. Arguments
    /// after the source go to the program unchanged, including flag-like
    /// arguments, and standard input belongs to the program. Compiler
    /// diagnostics stay on standard error and the program's exit status is
    /// forwarded. A saved component runs only when an independently provisioned
    /// Executor matches its exact bytes.
    Run(run_cmd::RunArgs),

    /// Probe a running node's localhost admin endpoint.
    ///
    /// Designed for distroless container exec probes, where curl and wget are
    /// intentionally unavailable.
    Healthcheck {
        /// Admin listener address.
        #[arg(
            long,
            value_name = "ADDR",
            default_value = "127.0.0.1:2026",
            env = "WW_HTTP_ADMIN"
        )]
        admin: String,

        /// Check serving readiness (`/readyz`) instead of liveness (`/healthz`).
        #[arg(long)]
        ready: bool,

        /// Also require `/version` to report this exact source revision.
        #[arg(long, value_name = "SHA")]
        expect_git_sha: Option<String>,

        /// Require an enabled Wasmtime cache with at least one successful hit
        /// or store in this process.
        #[arg(long)]
        require_cache_enabled: bool,

        /// Require an enabled Wasmtime cache to have loaded an entry. This
        /// proves a cache entry survived from an earlier process and is meant
        /// for post-restart monitoring, not a first cold boot.
        #[arg(long)]
        require_cache_warm: bool,

        /// Per-request timeout in seconds.
        #[arg(long, default_value_t = 2)]
        timeout_secs: u64,
    },

    /// Generate a new Ed25519 identity secret.
    ///
    /// Create a private identity file without replacing an existing key:
    ///
    ///     ww keygen --output ~/.ww/identity
    ///
    /// Omitting --output sends the secret to stdout.
    Keygen {
        /// Write the secret to a file instead of stdout.
        #[arg(long, value_name = "PATH")]
        output: Option<PathBuf>,
    },

    /// Manage the wetware background daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },

    /// Pull an OCI container image layout into the local private store.
    ///
    /// Registry acquisition verifies the selected linux/arm64 image without
    /// preparing an archive or granting execution authority.
    #[cfg(native_pull)]
    Pull(pull_cmd::PullArgs),

    /// Publish a built image tree to IPFS.
    ///
    /// Imports the tree as a directory and reports its root CID.
    /// Uses the legacy directory importer, separate from `boot` snapshots.
    ///
    /// Requires at least one bin/*.wasm file (run 'ww build' first).
    Push {
        /// Path to the wetware environment (default: current directory)
        #[arg(default_value = ".", value_name = "PATH")]
        path: PathBuf,

        /// IPFS HTTP API endpoint
        #[arg(long, default_value = "http://localhost:5001")]
        ipfs_url: String,
    },

    /// Install the native Host, baseline FHS, and identity without daemon registration.
    Install(installation::InstallArgs),

    /// Install this locally built Host into the managed installation.
    #[command(hide = true)]
    InstallDev,

    /// Replace only the native Host through the authenticated upgrade transaction.
    Upgrade(upgrade_cmd::UpgradeArgs),

    /// Remove owned software and daemon registration; preserve identity and user state.
    Uninstall {
        #[arg(long)]
        check: bool,
        #[arg(long)]
        json: bool,
    },

    /// Check the development environment for required and optional tools.
    ///
    /// Verifies the pinned native wasm32-wasip3 toolchain and Cargo.
    /// Optionally checks for Kubo (IPFS) and Ollama (LLM).
    ///
    /// Exit code 0 if all required checks pass; 1 otherwise.
    /// Optional checks never cause a non-zero exit.
    Doctor {
        /// Check only a private native profile and its local assets. Never launch.
        #[cfg(native_cells)]
        #[arg(long, value_name = "PATH")]
        native_profile: Option<PathBuf>,
    },

    /// Manage wetware namespaces.
    ///
    /// Namespaces map names (like `ww`) to IPFS directory trees that are
    /// mounted as FHS layers at boot. The standard library ships as the
    /// `ww` namespace.
    Ns {
        #[command(subcommand)]
        action: NsAction,
    },

    /// OCI container image operations via IPFS.
    Oci {
        #[command(subcommand)]
        action: OciAction,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Register an existing installation as a disabled user service. Does not start it.
    Install {
        #[command(flatten)]
        boot: Box<BootArgs>,
        #[arg(long)]
        check: bool,
        #[arg(long)]
        json: bool,
    },
    /// Stop, disable, and remove owned registration; retain a configuration backup.
    Uninstall {
        #[arg(long)]
        check: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum OciAction {
    /// Disabled until authenticated OCI release artifacts are available.
    Import {
        /// Use a specific CID instead of resolving IPNS.
        #[arg(long)]
        cid: Option<String>,

        /// Write the image tar to stdout instead of loading automatically.
        #[arg(long)]
        stdout: bool,

        /// IPFS HTTP API endpoint.
        #[arg(long, default_value = "http://localhost:5001", env = "IPFS_API")]
        ipfs_url: String,
    },
}

#[derive(Subcommand)]
enum NsAction {
    /// List configured namespaces.
    List,

    /// Add or update a namespace.
    ///
    /// Writes a config file to ~/.ww/etc/ns/<name>.
    Add {
        /// Namespace name (e.g., 'ww', 'myorg')
        #[arg(value_name = "NAME")]
        name: String,

        /// IPNS key for live resolution
        #[arg(long, value_name = "KEY")]
        ipns: Option<String>,

        /// Bootstrap IPFS path (e.g., /ipfs/bafyrei...)
        #[arg(long, value_name = "PATH")]
        bootstrap: Option<String>,
    },

    /// Remove a namespace.
    Remove {
        /// Namespace name to remove
        #[arg(value_name = "NAME")]
        name: String,
    },

    /// Resolve a namespace to its current IPFS CID.
    Resolve {
        /// Namespace name to resolve
        #[arg(value_name = "NAME")]
        name: String,
        /// HTTP Routing V1 gateway for signed IPNS records.
        #[arg(
            long,
            default_value = "http://localhost:8080",
            env = "IPFS_ROUTING_API"
        )]
        ipns_routing_url: String,
    },
}

/// Strip the `/p2p/<peer-id>` suffix from a multiaddr string, if present.
fn strip_p2p_suffix(addr: &str) -> &str {
    if let Some(idx) = addr.find("/p2p/") {
        &addr[..idx]
    } else {
        addr
    }
}

/// Parse Kubo bootstrap info into a `KuboBootstrapInfo` suitable for seeding
/// the in-process Kademlia client.
///
/// Prefers a loopback TCP address (the typical case when Kubo runs locally).
/// Falls back to any parseable TCP multiaddr.  Returns `None` if no suitable
/// address can be found.
fn parse_kubo_bootstrap(info: &ipfs::KuboInfo) -> Option<host::KuboBootstrapInfo> {
    let peer_id: libp2p::PeerId = info.peer_id.parse().ok()?;

    // Try loopback TCP first (Kubo on same machine), then any TCP addr.
    let addr = info
        .swarm_addrs
        .iter()
        .filter_map(|s| strip_p2p_suffix(s).parse::<Multiaddr>().ok())
        .find(|a| {
            let s = a.to_string();
            s.contains("/ip4/127.0.0.1/tcp/") || s.contains("/ip4/127.0.0.1/udp/")
        })
        .or_else(|| {
            info.swarm_addrs
                .iter()
                .filter_map(|s| strip_p2p_suffix(s).parse::<Multiaddr>().ok())
                .find(|a| a.to_string().contains("/tcp/"))
        })?;

    tracing::info!(
        kubo_peer = %peer_id,
        %addr,
        "Bootstrapping Kad client against Kubo (Amino DHT)"
    );

    Some(host::KuboBootstrapInfo { peer_id, addr })
}

/// Environment override for the kubo-readiness wait deadline, in seconds.
/// `0` means wait indefinitely (the production posture).
const KUBO_WAIT_MAX_SECS_ENV: &str = "WW_KUBO_WAIT_MAX_SECS";

/// Default kubo-readiness deadline when [`KUBO_WAIT_MAX_SECS_ENV`] is unset.
/// Generous enough to cover a kubo sidecar coming up alongside `ww`, short
/// enough that a dev running `ww boot` without kubo gets a clear error rather
/// than an indefinite hang. Deploys set the env to `0` for unbounded waiting.
const KUBO_WAIT_DEFAULT_SECS: u64 = 120;

/// Environment override for how long one retryable Kubo boot call may keep
/// retrying. `0` means retry indefinitely.
const KUBO_BOOT_RETRY_MAX_SECS_ENV: &str = "WW_KUBO_BOOT_RETRY_MAX_SECS";

/// Development default for the retry budget. Production may opt into
/// indefinite recovery independently of the initial Kubo-readiness wait.
const KUBO_BOOT_RETRY_MAX_SECS_DEFAULT: u64 = 120;

/// Environment override for a single Kubo-dependent boot operation. A timeout
/// here never applies to guest content transfer or ordinary DHT operations.
const KUBO_BOOT_OPERATION_TIMEOUT_SECS_ENV: &str = "WW_KUBO_BOOT_OPERATION_TIMEOUT_SECS";

/// Long enough for normal cold IPNS/DHT work, short enough to turn a Kubo
/// no-progress state into an observable retry instead of a permanently
/// liveness-green, readiness-closed process.
const KUBO_BOOT_OPERATION_TIMEOUT_DEFAULT_SECS: u64 = 90;

fn kubo_env_u64(name: &str, default: u64) -> Result<u64> {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .with_context(|| format!("{name} must be an unsigned integer, got {value:?}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(anyhow::anyhow!("failed to read {name}: {error}")),
    }
}

fn kubo_wait_max_secs() -> Result<u64> {
    kubo_env_u64(KUBO_WAIT_MAX_SECS_ENV, KUBO_WAIT_DEFAULT_SECS)
}

fn kubo_boot_retry_max_secs() -> Result<u64> {
    kubo_env_u64(
        KUBO_BOOT_RETRY_MAX_SECS_ENV,
        KUBO_BOOT_RETRY_MAX_SECS_DEFAULT,
    )
}

fn kubo_boot_operation_timeout_secs() -> Result<u64> {
    let secs = kubo_env_u64(
        KUBO_BOOT_OPERATION_TIMEOUT_SECS_ENV,
        KUBO_BOOT_OPERATION_TIMEOUT_DEFAULT_SECS,
    )?;
    if secs == 0 {
        bail!(
            "{KUBO_BOOT_OPERATION_TIMEOUT_SECS_ENV}=0 is unsafe for boot-critical Kubo calls; use a positive number"
        );
    }
    Ok(secs)
}

/// Core of [`wait_for_kubo_ready`] with an explicit deadline (`max_secs`; `0` =
/// unbounded), split out so tests can drive it without touching process env.
async fn wait_for_kubo_ready_with(client: &ipfs::HttpClient, max_secs: u64) -> Result<()> {
    use std::time::{Duration, Instant};

    let deadline = (max_secs > 0).then(|| Instant::now() + Duration::from_secs(max_secs));

    // Fast path: usually kubo is already up.
    if client.kubo_info().await.is_ok() {
        return Ok(());
    }

    let mut backoff = Duration::from_millis(500);
    let backoff_cap = Duration::from_secs(15);
    let started = Instant::now();
    let mut attempt: u64 = 0;

    loop {
        attempt += 1;
        match client.kubo_info().await {
            Ok(_) => {
                tracing::info!(
                    attempt,
                    waited_secs = started.elapsed().as_secs(),
                    "kubo reachable; proceeding with boot"
                );
                return Ok(());
            }
            Err(e) => {
                let waited = started.elapsed();
                // Escalate to warn after the first few misses so a genuinely
                // stuck dependency is visible in logs, while a normal
                // startup race stays quiet.
                if attempt <= 3 {
                    tracing::debug!(attempt, error = %e, "kubo not ready; waiting");
                } else {
                    tracing::warn!(
                        attempt,
                        waited_secs = waited.as_secs(),
                        error = %e,
                        "kubo still not ready; retrying (staying alive rather than crash-looping)"
                    );
                }

                if let Some(deadline) = deadline {
                    if Instant::now() + backoff >= deadline {
                        anyhow::bail!(
                            "kubo not reachable after {}s at {}; set {}=0 to wait indefinitely",
                            waited.as_secs(),
                            client.base_url(),
                            KUBO_WAIT_MAX_SECS_ENV
                        );
                    }
                }

                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(backoff_cap);
            }
        }
    }
}

/// Parse a hex-encoded contract address (with or without 0x prefix) into 20 bytes.
fn parse_contract_address(s: &str) -> Result<[u8; 20]> {
    let hex_str = s.strip_prefix("0x").unwrap_or(s);
    let bytes = hex::decode(hex_str).context("Invalid hex in --stem address")?;
    if bytes.len() != 20 {
        bail!(
            "Contract address must be 20 bytes, got {} bytes",
            bytes.len()
        );
    }
    let mut addr = [0u8; 20];
    addr.copy_from_slice(&bytes);
    Ok(addr)
}

fn configured_atom_source(
    rpc_url: &str,
    contract: [u8; 20],
    chain_id: Option<u64>,
) -> Result<ww::stem::atom::Source> {
    ww::stem::atom::Source::new(ww::stem::atom::Config::new(
        rpc_url.to_owned(),
        contract,
        chain_id.context("--stem requires --chain-id")?,
    ))
}

struct AdvisoryTask(tokio::task::JoinHandle<()>);

impl Drop for AdvisoryTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn atom_advisory_candidates(
    http_url: String,
    ws_url: String,
    contract_address: [u8; 20],
) -> (watch::Receiver<Option<Vec<u8>>>, AdvisoryTask) {
    let (candidate_tx, candidate_rx) = watch::channel(None);
    let task = tokio::spawn(async move {
        let start_block = match atom::current_block_number(&http_url).await {
            Ok(block) => block,
            Err(error) => {
                tracing::debug!(%error, "Atom advisory setup failed; speculation disabled");
                return;
            }
        };
        let indexer = std::sync::Arc::new(atom::AtomIndexer::new(atom::IndexerConfig {
            ws_url,
            http_url,
            contract_address,
            start_block,
            getlogs_max_range: 2_000,
            reconnection: atom::ReconnectionConfig::default(),
        }));
        let mut events = indexer.subscribe();
        let relay = async move {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        candidate_tx.send_replace(Some(event.cid));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(skipped, "Atom advisory events lagged; using latest event");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        };
        tokio::select! {
            result = std::sync::Arc::clone(&indexer).run() => {
                if let Err(error) = result {
                    tracing::debug!(%error, "Atom advisory indexer stopped; speculation disabled");
                }
            }
            _ = relay => {}
        }
    });
    (candidate_rx, AdvisoryTask(task))
}

impl Commands {
    async fn run(self) -> Result<()> {
        let json_failure = match &self {
            Commands::Install(args) if args.json => Some("install"),
            Commands::Image {
                action: image_cmd::ImageAction::Upgrade(args),
            } if args.json => Some(installation::IMAGE_UPGRADE_OPERATION),
            Commands::Uninstall { json: true, .. } => Some("uninstall"),
            Commands::Daemon {
                action: DaemonAction::Install { json: true, .. },
            } => Some("daemon install"),
            Commands::Daemon {
                action: DaemonAction::Uninstall { json: true, .. },
            } => Some("daemon uninstall"),
            _ => None,
        };
        let result = match self {
            Commands::Image { action } => action.run().await,
            Commands::Init { name } => Self::init(name).await,
            Commands::Build { path } => Self::build(path).await,
            Commands::Auth {
                action: auth_cmd::AuthAction::Check(host),
            } => host.invoke(auth_cmd::Operation::Check).await,
            #[cfg(unix)]
            Commands::Glia { action } => action.run().await,
            Commands::Stat(host) => host.invoke(auth_cmd::Operation::Stat).await,
            Commands::Run(_) => unreachable!("run uses the command client entrypoint"),
            Commands::Boot(BootArgs {
                #[cfg(native_cells)]
                native_profile,
                mounts: mount_args,
                namespace_root,
                fhs_root,
                root_cid,
                listen,
                wasm_debug,
                identity,
                insecure_ephemeral,
                stem,
                ipns_stem,
                ipns_routing_url,
                rpc_url,
                ws_url,
                chain_id,
                confirmation_depth: _,
                executor_threads,
                http_listen,
                http_dial,
                runtime_cache_policy,
                with_http_admin,
                discover,
                ipfs_url,
            }) => {
                let (installed_baseline, mounts) = Self::startup_mounts(
                    &mount_args,
                    fhs_root,
                    root_cid,
                    stem.is_some() || ipns_stem.is_some(),
                )?;
                // Identity is passed separately — NOT as a mount.
                // The host reads it to create the signing key for the Membrane.
                // It must never enter the merged FHS tree (which is preopened
                // to guests and published to IPFS).
                let identity_path = identity.map(PathBuf::from);
                let listen = if listen.is_empty() {
                    daemon_cmd::default_listen()
                        .iter()
                        .map(|s| s.parse())
                        .collect::<Result<Vec<_>, _>>()
                        .context("parse default listen multiaddrs")?
                } else {
                    listen
                };
                Self::run_with_mounts(
                    #[cfg(native_cells)]
                    native_profile,
                    mounts,
                    installed_baseline,
                    namespace_root,
                    identity_path,
                    insecure_ephemeral,
                    listen,
                    wasm_debug,
                    stem,
                    ipns_stem,
                    ipns_routing_url,
                    rpc_url,
                    ws_url,
                    chain_id,
                    executor_threads,
                    http_listen,
                    http_dial.into(),
                    runtime_cache_policy,
                    admin_listen_addr(with_http_admin),
                    discover,
                    ipfs_url,
                )
                .await
            }
            Commands::Healthcheck {
                admin,
                ready,
                expect_git_sha,
                require_cache_enabled,
                require_cache_warm,
                timeout_secs,
            } => {
                Self::healthcheck(
                    admin,
                    ready,
                    expect_git_sha,
                    require_cache_enabled,
                    require_cache_warm,
                    timeout_secs,
                )
                .await
            }
            Commands::Daemon { action } => match action {
                DaemonAction::Install { boot, check, json } => {
                    daemon_cmd::daemon_install(*boot, check, json).await
                }
                DaemonAction::Uninstall { check, json } => {
                    daemon_cmd::daemon_uninstall(check, json).await
                }
            },
            Commands::Install(args) => installation::install(args).await,
            Commands::InstallDev => upgrade_cmd::install_dev(),
            Commands::Uninstall { check, json } => installation::uninstall(check, json).await,
            Commands::Upgrade(args) => upgrade_cmd::run(args).await,
            Commands::Keygen { output } => Self::keygen(output).await,
            #[cfg(native_pull)]
            Commands::Pull(args) => args.run().await,
            Commands::Push { path, ipfs_url } => Self::push(path, ipfs_url).await,
            Commands::Doctor {
                #[cfg(native_cells)]
                native_profile,
            } => {
                #[cfg(native_cells)]
                if let Some(path) = native_profile {
                    ww::native::Operator::load(path).await?;
                    println!("Native inputs verified. Boot checks execution-generation compatibility of the selected kernel and policy. Launch and isolation remain untested.");
                    return Ok(());
                }
                Self::doctor().await
            }
            Commands::Oci { action } => match action {
                OciAction::Import {
                    cid,
                    stdout,
                    ipfs_url,
                } => Self::oci_import(cid, stdout, ipfs_url).await,
            },
            Commands::Ns { action } => match action {
                NsAction::List => Self::ns_list().await,
                NsAction::Add {
                    name,
                    ipns,
                    bootstrap,
                } => Self::ns_add(name, ipns, bootstrap).await,
                NsAction::Remove { name } => Self::ns_remove(name).await,
                NsAction::Resolve {
                    name,
                    ipns_routing_url,
                } => ns_cmd::ns_resolve(name, ipns_routing_url).await,
            },
        };
        if let (Some(operation), Err(error)) = (json_failure, &result) {
            let root = dirs::home_dir().map(|home| home.join(".ww"));
            println!(
                "{}",
                serde_json::json!({
                    "version": 1, "operation": operation, "status": "failed",
                    "error": format!("{error:#}"), "activation": null,
                    "changed_paths": null,
                    "recovery": {
                        "pending_host": root.as_ref().is_some_and(|p| p.join("host-upgrade.json").exists()),
                        "pending_fhs": root.as_ref().is_some_and(|p| p.join("image-update.json").exists()),
                        "installation_complete": root.as_ref().and_then(|p| ww::installation_state::Receipt::read(p).ok().flatten()).map(|r| r.complete),
                        "service_record": root.map(|p| p.join("daemon.json")),
                    },
                })
            );
        }
        result
    }

    async fn admin_get(admin: &str, path: &str, timeout_secs: u64) -> Result<(u16, String)> {
        if admin.trim().eq_ignore_ascii_case("off") {
            bail!("admin endpoint is disabled");
        }
        let request = async {
            let mut stream = tokio::net::TcpStream::connect(admin)
                .await
                .with_context(|| format!("connect to admin endpoint at {admin}"))?;
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: {admin}\r\nConnection: close\r\n\r\n");
            stream
                .write_all(request.as_bytes())
                .await
                .context("write admin request")?;
            let mut response = Vec::new();
            stream
                .read_to_end(&mut response)
                .await
                .context("read admin response")?;
            let response = String::from_utf8(response).context("admin response was not UTF-8")?;
            let (head, body) = response
                .split_once("\r\n\r\n")
                .context("admin response was not valid HTTP")?;
            let status = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .context("admin response did not include a status")?
                .parse::<u16>()
                .context("admin response status was not numeric")?;
            Ok((status, body.to_string()))
        };

        tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), request)
            .await
            .with_context(|| format!("admin request to {path} timed out"))?
    }

    fn validate_version(
        body: &str,
        expected_git_sha: Option<&str>,
        require_cache_enabled: bool,
        require_cache_warm: bool,
    ) -> Result<()> {
        let version: serde_json::Value =
            serde_json::from_str(body).context("parse /version response")?;
        if let Some(expected) = expected_git_sha {
            let actual = version["git_sha"]
                .as_str()
                .context("/version omitted git_sha")?;
            if actual != expected {
                bail!("source revision mismatch: expected {expected}, found {actual}");
            }
        }
        if require_cache_enabled || require_cache_warm {
            let state = version["wasmtime_cache_state"]
                .as_str()
                .context("/version omitted wasmtime_cache_state")?;
            if state != "enabled" {
                bail!("Wasmtime cache is not enabled: state={state}");
            }
            let hits = version["wasmtime_cache_hits_total"]
                .as_u64()
                .context("/version omitted wasmtime_cache_hits_total")?;
            let stores = version["wasmtime_cache_stores_total"]
                .as_u64()
                .context("/version omitted wasmtime_cache_stores_total")?;
            if require_cache_enabled && hits == 0 && stores == 0 {
                bail!("Wasmtime cache is enabled but has recorded no hits or stores");
            }
            if require_cache_warm && hits == 0 {
                bail!(
                    "Wasmtime cache has no recorded load; require-cache-warm needs a prior-process cache hit"
                );
            }
        }
        Ok(())
    }

    async fn healthcheck(
        admin: String,
        ready: bool,
        expect_git_sha: Option<String>,
        require_cache_enabled: bool,
        require_cache_warm: bool,
        timeout_secs: u64,
    ) -> Result<()> {
        let path = if ready { "/readyz" } else { "/healthz" };
        let (status, body) = Self::admin_get(&admin, path, timeout_secs).await?;
        if status != 200 {
            bail!("{path} returned HTTP {status}: {}", body.trim());
        }

        if expect_git_sha.is_some() || require_cache_enabled || require_cache_warm {
            let (status, body) = Self::admin_get(&admin, "/version", timeout_secs).await?;
            if status != 200 {
                bail!("/version returned HTTP {status}: {}", body.trim());
            }
            Self::validate_version(
                &body,
                expect_git_sha.as_deref(),
                require_cache_enabled,
                require_cache_warm,
            )?;
        }

        println!("ok");
        Ok(())
    }

    /// Initialize a new typed cell guest project.
    async fn init(name: String) -> Result<()> {
        let target_dir = PathBuf::from(&name);

        if target_dir.exists() {
            bail!("Directory already exists: {}", target_dir.display());
        }

        // Create directory structure
        std::fs::create_dir_all(target_dir.join("src"))?;

        // foo.capnp — skeleton interface
        let iface_name = to_pascal_case(&name);
        let file_id: u64 = {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut h = DefaultHasher::new();
            name.hash(&mut h);
            h.finish() | (1u64 << 63)
        };
        let capnp_content = format!(
            r#"# {name} capability interface.

@0x{file_id:016x};

interface {iface_name} {{
  hello @0 (name :Text) -> (greeting :Text);
  # Replace with your methods.
}}
"#,
        );
        std::fs::write(target_dir.join(format!("{name}.capnp")), capnp_content)?;

        // Cargo.toml
        let cargo_toml = format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2021"

[workspace]  # standalone — not part of the host workspace

[dependencies]
capnp     = "0.25.3"
capnp-rpc = "0.25.0"
log       = "0.4"
system    = {{ path = "../../std/system" }}

[lib]
crate-type = ["cdylib"]

[build-dependencies]
capnpc    = "0.25.3"

[patch.crates-io]
capnp = {{ git = "https://github.com/wetware/capnproto-rust", rev = "25261268e254b2d45283233e7feebe79389a1509" }}
capnp-rpc = {{ git = "https://github.com/wetware/capnproto-rust", rev = "25261268e254b2d45283233e7feebe79389a1509" }}
"#
        );
        std::fs::write(target_dir.join("Cargo.toml"), cargo_toml)?;

        // build.rs — compiles the application schema; system provides platform bindings.
        let build_rs = format!(
            r#"fn main() {{
    capnpc::CompilerCommand::new()
        .file("{name}.capnp")
        .run()
        .expect("failed to compile {name}.capnp");
    println!("cargo:rerun-if-changed={name}.capnp");
}}
"#,
        );
        std::fs::write(target_dir.join("build.rs"), build_rs)?;

        // src/lib.rs — guest entry point
        let lib_rs = format!(
            r#"use std::rc::Rc;

use capnp::capability::Promise;
use system::{{system_capnp, Guest}};

#[allow(dead_code)]
mod {name}_capnp {{
    include!(concat!(env!("OUT_DIR"), "/{name}_capnp.rs"));
}}

type Membrane = system_capnp::membrane::Client;

// ---------------------------------------------------------------------------
// {iface_name} implementation
// ---------------------------------------------------------------------------

struct {iface_name}Impl;

#[allow(refining_impl_trait)]
impl {name}_capnp::{snake_name}::Server for {iface_name}Impl {{
    fn hello(
        self: Rc<Self>,
        params: {name}_capnp::{snake_name}::HelloParams,
        mut results: {name}_capnp::{snake_name}::HelloResults,
    ) -> Promise<(), capnp::Error> {{
        let name = capnp_rpc::pry!(capnp_rpc::pry!(params.get()).get_name())
            .to_str()
            .unwrap_or("world");
        results
            .get()
            .set_greeting(&format!("Hello, {{name}}!"));
        Promise::ok(())
    }}
}}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

struct {iface_name}Guest;

impl Guest for {iface_name}Guest {{
    async fn run() -> Result<(), ()> {{
        // Export the service capability through the guest RPC session.
        let impl_ = {iface_name}Impl;
        let client: {name}_capnp::{snake_name}::Client = capnp_rpc::new_client(impl_);
        log::info!("{name}: cell mode");
        let result = system::serve(client.client, |_membrane: Membrane| async move {{
            std::future::pending().await
        }})
        .await;
        result.map_err(|error| {{
            log::error!("{name} RPC failed: {{error}}");
        }})
    }}
}}

system::export!({iface_name}Guest);
"#,
            snake_name = name.replace('-', "_"),
        );
        std::fs::write(target_dir.join("src/lib.rs"), lib_rs)?;

        println!("Initialized cell project: {name}/");
        println!("  {name}.capnp            — capability interface (edit this)");
        println!("  Cargo.toml              — project configuration");
        println!("  build.rs                — schema compilation");
        println!("  src/lib.rs              — guest entry point");
        println!();
        println!("\u{2697}\u{fe0f}  Next steps:");
        println!("  1. Edit {name}.capnp with your interface methods");
        println!("  2. Implement the server in src/lib.rs");
        println!("  3. ww build {name}");
        Ok(())
    }

    async fn build(path: PathBuf) -> Result<()> {
        // Resolve '.' and relative spellings before deriving the image filename.
        let path = path
            .canonicalize()
            .with_context(|| format!("Failed to resolve project directory: {}", path.display()))?;
        let cargo_toml = path.join("Cargo.toml");

        if !cargo_toml.exists() {
            bail!(
                "Cargo.toml not found at: {}\n\
                 \n\
                 Please run 'ww init' first to scaffold a new environment.",
                cargo_toml.display()
            );
        }

        println!("Building WASM artifact for: {}", path.display());

        let toolchain = p3_toolchain::Toolchain::discover_and_validate()
            .context("Native WASI P3 toolchain is unavailable. Run 'ww doctor' for details")?;
        let target_root = path.join("target");

        let output = std::process::Command::new("cargo")
            .arg(format!("+{}", p3_toolchain::NIGHTLY))
            .args(["build", "-Z", "build-std=std,panic_abort"])
            .args(["--target", "wasm32-wasip3", "--release"])
            .arg("--message-format=json-render-diagnostics")
            .arg("--manifest-path")
            .arg(&cargo_toml)
            .env("CARGO_TARGET_WASM32_WASIP3_LINKER", &toolchain.component_ld)
            .env("CARGO_ENCODED_RUSTFLAGS", toolchain.encoded_rustflags())
            .env("CARGO_TARGET_DIR", &target_root)
            .output()
            .context("Failed to execute cargo build")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);

            bail!("cargo build failed:\n{}", stderr);
        }

        let src_wasm = built_wasm_artifact(&output.stdout, &cargo_toml)?;
        toolchain.validate_component(&src_wasm)?;

        // Copy WASM to bin/<name>.wasm
        let bin_dir = path.join("bin");
        std::fs::create_dir_all(&bin_dir).context("Failed to create bin directory")?;

        let project_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Project directory must have a UTF-8 name")?;
        let dst_wasm = bin_dir.join(format!("{project_name}.wasm"));
        std::fs::copy(&src_wasm, &dst_wasm).context(format!(
            "Failed to copy {} to {}",
            src_wasm.display(),
            dst_wasm.display()
        ))?;

        println!("  bin/{project_name}.wasm");

        println!("Build complete: {}", path.display());
        Ok(())
    }

    /// Resolve the node's Ed25519 signing key.
    ///
    /// If an explicit `identity_path` is provided, load the key from it.
    /// Otherwise load `~/.ww/identity` by default.
    ///
    /// Ephemeral identity is only allowed when `allow_ephemeral` is true.
    ///
    /// The identity file is intentionally kept OUT of the merged FHS tree
    /// so that guests cannot read the private key via WASI filesystem access.
    /// Guests access signing only through the Signer capability in the Membrane.
    ///
    /// Returns `(signing_key, verifying_key, source_description)`.
    fn resolve_identity(
        identity_path: Option<&std::path::Path>,
        allow_ephemeral: bool,
    ) -> Result<(ed25519_dalek::SigningKey, VerifyingKey, &'static str)> {
        let default_path = std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".ww/identity"));

        let resolved_path = identity_path
            .map(std::path::Path::to_path_buf)
            .or(default_path);

        if let Some(path) = resolved_path {
            if path.exists() {
                let path_str = path.to_str().context("identity path is non-UTF-8")?;
                let sk = ww::keys::load(path_str)?;
                let vk = sk.verifying_key();
                return Ok((sk, vk, "file"));
            }

            if allow_ephemeral {
                tracing::warn!(
                    path = %path.display(),
                    "Identity file not found; using insecure ephemeral key (--insecure-ephemeral)"
                );
                let sk = ww::keys::generate()?;
                let vk = sk.verifying_key();
                return Ok((sk, vk, "ephemeral"));
            }

            bail!(
                "Identity file not found: {}\n\
                 `ww boot` requires a persistent identity by default.\n\
                 Create the missing file with: ww keygen --output {}\n\
                 Or bypass (insecure, ephemeral) with: --insecure-ephemeral",
                path.display(),
                if identity_path.is_some() {
                    "PATH (use the path above)"
                } else {
                    "~/.ww/identity"
                }
            );
        }

        if allow_ephemeral {
            tracing::warn!(
                "No HOME directory detected; using insecure ephemeral key (--insecure-ephemeral)"
            );
            let sk = ww::keys::generate()?;
            let vk = sk.verifying_key();
            Ok((sk, vk, "ephemeral"))
        } else {
            bail!(
                "No identity path provided and HOME is unset.\n\
                 Pass --identity <path> or use --insecure-ephemeral (insecure)."
            )
        }
    }

    /// Shared invocation-time source selection for boot and image check.
    fn startup_mounts(
        mount_args: &[String],
        fhs_root: Option<PathBuf>,
        root_cid: Option<cid::Cid>,
        authoritative_source: bool,
    ) -> Result<(Option<ww::cell::mount::Mount>, Vec<ww::cell::mount::Mount>)> {
        let home = dirs::home_dir();
        anyhow::ensure!(
            usize::from(fhs_root.is_some())
                + usize::from(root_cid.is_some())
                + usize::from(authoritative_source)
                <= 1,
            "select only one root source with --fhs-root / WW_FHS_ROOT, --root-cid, --stem, or --ipns-stem"
        );
        let baseline = if let Some(cid) = root_cid {
            image::validate_image_root_cid(cid)?;
            Some(ww::cell::mount::Mount {
                source: format!("/ipfs/{cid}"),
                target: image::GuestTarget::root(),
            })
        } else if authoritative_source {
            None
        } else {
            Some(Self::installed_baseline_mount(fhs_root, home.as_deref())?.context(
                "No installed FHS. Install an image or select --fhs-root, --root-cid, --stem, or --ipns-stem",
            )?)
        };
        let mut mounts = ww::cell::mount::parse_args(mount_args)?;
        ww::cell::mount::freeze_local_paths(
            &mut mounts,
            &std::env::current_dir().context("read invocation CWD")?,
            home.as_deref(),
        )?;
        Ok((baseline, mounts))
    }

    /// Discover the publishable baseline without importing private installation state.
    fn installed_baseline_mount(
        configured: Option<PathBuf>,
        home: Option<&Path>,
    ) -> Result<Option<ww::cell::mount::Mount>> {
        let explicit = configured.is_some();
        let Some(mut path) = configured.or_else(|| home.map(|home| home.join(".ww/fhs"))) else {
            return Ok(None);
        };
        if let Ok(relative) = path.strip_prefix("~") {
            path = home
                .context("HOME is required for a ~/ FHS root")?
                .join(relative);
        }
        anyhow::ensure!(
            path.is_absolute(),
            "--fhs-root / WW_FHS_ROOT must be an absolute FHS directory: {}",
            path.display()
        );
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if !explicit && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("inspect installed FHS {}; install a canonical FHS or set --fhs-root to an existing directory", path.display())),
        };
        anyhow::ensure!(
            metadata.is_dir(),
            "installed FHS must be a directory without symlink traversal: {}",
            path.display()
        );
        if let Some(home) = home {
            let root = path
                .canonicalize()
                .context("resolve installed FHS for private-state check")?;
            let home = home
                .canonicalize()
                .context("resolve HOME for private-state check")?;
            let private = home.join(".ww");
            let private = match private.canonicalize() {
                Ok(private) => private,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => private,
                Err(error) => return Err(error).context("resolve private installation directory"),
            };
            anyhow::ensure!(
                !private.starts_with(&root),
                "installed FHS must not contain private installation state: {}",
                path.display()
            );
        }
        Ok(Some(ww::cell::mount::Mount {
            source: path
                .to_str()
                .context("installed FHS path is not UTF-8")?
                .to_owned(),
            target: image::GuestTarget::root(),
        }))
    }

    /// Require an installed baseline, explicit image, or authoritative source before Host services.
    fn startup_namespaces(
        mounts: &[ww::cell::mount::Mount],
        namespace_roots: &[PathBuf],
        authoritative_source: bool,
        installed_baseline: bool,
    ) -> Result<Vec<ww::ns::NamespaceConfig>> {
        image::validate_mounts_virtual(mounts)?;
        // Metadata preflight keeps invalid local input actionable during a
        // backend outage. Capture still performs authoritative no-follow reads.
        for mount in mounts
            .iter()
            .filter(|mount| ww::cell::mount::is_local_source(&mount.source))
        {
            let metadata = std::fs::symlink_metadata(&mount.source)
                .with_context(|| format!("inspect local mount source {:?}", mount.source))?;
            anyhow::ensure!(
                metadata.is_dir() || metadata.is_file(),
                "local mount source must be a regular file or directory (symlinks are not allowed): {:?}",
                mount.source
            );
            anyhow::ensure!(
                !mount.is_root() || metadata.is_dir(),
                "root mount requires a directory; give file {:?} an explicit guest target",
                mount.source
            );
        }
        let scan_roots: Vec<_> = namespace_roots.iter().map(PathBuf::as_path).collect();
        let configs = ww::ns::scan_namespace_configs(&scan_roots)
            .context("Failed to scan namespace configs")?;
        let mut namespace_images = 0;
        for config in &configs {
            if let Some(source) = config.ipfs_path()? {
                // Validate configured image syntax before waiting on Kubo.
                ww::cell::mount::parse_args(&[source])?;
                namespace_images += 1;
            }
        }
        anyhow::ensure!(
            mounts.len() + namespace_images + usize::from(authoritative_source) + usize::from(installed_baseline)
                <= ww::cell::mount::MAX_MOUNT_OPERATIONS,
            "mount operation limit exceeded (including installed baseline, namespace images, and authoritative head)"
        );
        anyhow::ensure!(
            authoritative_source != installed_baseline,
            "startup requires exactly one image root"
        );
        Ok(configs)
    }

    /// Discover the Host's publisher without selecting it as an overlay.
    fn host_namespace_publisher() -> Result<Option<ww::ns::NamespaceConfig>> {
        let Some(home) = dirs::home_dir() else {
            return Ok(None);
        };
        let path = home.join(".ww/etc/ns/ww");
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read publisher config {}", path.display()))
            }
        };
        let config = ww::ns::NamespaceConfig::parse("ww", &content);
        config.validate()?;
        Ok(Some(config))
    }

    /// Generate a new Ed25519 identity secret.
    async fn keygen(output: Option<PathBuf>) -> Result<()> {
        let sk = ww::keys::generate()?;
        let kp = ww::keys::to_libp2p(&sk)?;
        let peer_id = kp.public().to_peer_id();

        if let Some(path) = output {
            installation::persist_identity(&path, &sk)?;
            eprintln!("Secret written to: {}", path.display());
        } else {
            println!("{}", ww::keys::encode(&sk));
        }

        eprintln!("Peer ID:        {peer_id}");
        eprintln!(
            "Verifying key:  {}",
            hex::encode(sk.verifying_key().as_bytes())
        );
        Ok(())
    }

    /// Run a wetware environment from parsed mounts.
    #[allow(clippy::too_many_arguments)]
    async fn run_with_mounts(
        #[cfg(native_cells)] native_profile: Option<PathBuf>,
        mounts: Vec<ww::cell::mount::Mount>,
        installed_baseline: Option<ww::cell::mount::Mount>,
        namespace_roots: Vec<PathBuf>,
        identity: Option<PathBuf>,
        insecure_ephemeral: bool,
        listen: Vec<Multiaddr>,
        wasm_debug: bool,
        stem: Option<String>,
        ipns_stem: Option<String>,
        ipns_routing_url: String,
        rpc_url: String,
        ws_url: String,
        chain_id: Option<u64>,
        executor_threads: usize,
        http_listen: Option<String>,
        http_dial: HttpDialGrants,
        runtime_cache_policy: String,
        with_http_admin: Option<String>,
        discovery: Option<String>,
        ipfs_url: String,
    ) -> Result<()> {
        #[cfg(native_cells)]
        let operator = match native_profile {
            Some(path) => Some(ww::native::Operator::load(path).await?),
            None => None,
        };
        let stem_contract = stem.as_deref().map(parse_contract_address).transpose()?;
        let atom_source = stem_contract
            .map(|contract| configured_atom_source(&rpc_url, contract, chain_id))
            .transpose()?;
        let ipns_stem_name = ipns_stem
            .as_deref()
            .map(ww::ipns::parse_name)
            .transpose()
            .context("parse --ipns-stem")?;
        let authoritative_source = stem_contract.is_some() || ipns_stem_name.is_some();
        let ns_configs = Self::startup_namespaces(
            &mounts,
            &namespace_roots,
            authoritative_source,
            installed_baseline.is_some(),
        )?;

        let (filesystem_owner, filesystem_resources) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::default(),
        )
        .context("failed to start Host filesystem lifecycle")?;
        let mut supervisor = ww::services::Host::new(
            std::sync::Arc::clone(&filesystem_resources),
            filesystem_owner,
        );
        let mut executor_pool_slot = None;
        let mut deployment_slot = None;
        let mut deployment_lifecycle_slot = None;
        let mut retained_startup_roots = Vec::new();
        let mut telemetry_guard = None;

        let outcome: Result<i32> = async {
        let lifecycle = filesystem_resources
            .try_filesystem_scope()
            .context("failed to reserve deployment filesystem root")?;
        let deployment_scope = lifecycle.0.clone();
        deployment_lifecycle_slot = Some(lifecycle);

        telemetry_guard = ww::config::init_tracing();
        ww::cell::engine::init_installed_cache(compilation_cache::installed_directory);

        let ipfs_client = ipfs::HttpClient::new(ipfs_url);

        // Resolve the host identity and start the local admin plane before
        // waiting on Kubo or resolving mounts. This keeps liveness and boot
        // phase diagnostics available during dependency outages.
        tracing::debug!("resolving identity...");
        let (sk, _verifying_key, identity_source) =
            Self::resolve_identity(identity.as_deref(), insecure_ephemeral)?;
        tracing::info!(source = identity_source, "Node identity resolved");
        let keypair = ww::keys::to_libp2p(&sk)?;
        let peer_id = keypair.public().to_peer_id();
        let network_state = ww::rpc::NetworkState::from_peer_id(peer_id.to_bytes());
        let runtime_status = ww::metrics::RuntimeStatus::starting();
        let (epoch_tx, epoch_rx) = watch::channel(Epoch::zero());
        let kernel_ready_gate =
            std::sync::Arc::new(authority::KernelReadyGate::new(epoch_rx.clone()));
        // Allocate the WAGI route map before the admin plane so registrations
        // and HTTP dispatch share one map.
        let route_registry = http_listen
            .as_ref()
            .map(|_| ww::dispatcher::server::new_registry());
        let version_info = ww::metrics::VersionInfo {
            git_sha: env!("WW_BUILD_GIT_SHA").to_string(),
            // The OCI runtime digest is not intrinsically visible inside a
            // container. Deployments may inject the authoritative value;
            // deploy verification still checks pod.status.imageID directly.
            oci_image_id: std::env::var("WW_OCI_IMAGE_ID")
                .ok()
                .filter(|value| !value.trim().is_empty()),
            kernel_identity: ww::kernel::IdentityState::pending(epoch_rx.clone()),
        };
        let kernel_identity = version_info.kernel_identity.clone();

        let wasmtime_cache_metrics = ww::cell::engine::wasmtime_cache_metrics();
        let executor_metrics = ww::services::ExecutorMetrics::default();
        let fuel_metrics = ww::cell::metrics::FuelMetrics::default();

        // Bind before spawning so an unavailable control-plane port is a
        // synchronous startup failure.
        if let Some(ref addr) = with_http_admin {
            let listen_addr: std::net::SocketAddr = addr
                .parse()
                .context("invalid --with-http-admin address (expected host:port)")?;
            let listener = std::net::TcpListener::bind(listen_addr)
                .with_context(|| format!("failed to bind --with-http-admin at {listen_addr}"))?;
            listener
                .set_nonblocking(true)
                .context("failed to configure --with-http-admin listener")?;
            supervisor.try_spawn(
                "admin",
                ww::metrics::AdminService {
                    listener,
                    peer_id: peer_id.to_string(),
                    network_state: network_state.clone(),
                    version_info,
                    runtime_status: runtime_status.clone(),
                    kernel_ready_gate: kernel_ready_gate.clone(),
                    route_registry: route_registry.clone(),
                    wasmtime_cache_metrics: wasmtime_cache_metrics.clone(),
                    executor_metrics: executor_metrics.clone(),
                    fuel_metrics: fuel_metrics.clone(),
                },
            )?;
        }

        // Every IPFS-backed boot operation below depends on Kubo. Wait before
        // namespace resolution, pinning, or mount assembly so a transient
        // outage remains observable through the already-running admin plane
        // instead of becoming a CrashLoopBackOff.
        runtime_status.set_phase("waiting-for-kubo");
        let kubo_wait_max_secs = kubo_wait_max_secs()?;
        let kubo_boot_retry_max_secs = kubo_boot_retry_max_secs()?;
        let kubo_operation_timeout_secs = kubo_boot_operation_timeout_secs()?;
        let retry_status = runtime_status.clone();
        let boot_ipfs_client = ipfs::BootClient::new(
            ipfs_client.clone(),
            kubo_boot_retry_max_secs,
            kubo_operation_timeout_secs,
        );
        let boot_ipfs_client = ww::ipns::PrivilegedHistory::Commit
            .configure(boot_ipfs_client, &ipns_routing_url)?
            .with_retry_observer(std::sync::Arc::new(move |operation, attempt| {
                retry_status.mark_degraded(format!("Kubo boot operation {operation} is retrying"));
                tracing::debug!(operation, attempt, "Kubo boot retry status updated");
            }));
        tracing::info!(
            retry_max_secs = kubo_boot_retry_max_secs,
            operation_timeout_secs = kubo_operation_timeout_secs,
            "Kubo boot retry policy configured"
        );
        tokio::select! {
            result = wait_for_kubo_ready_with(&ipfs_client, kubo_wait_max_secs) => result?,
            service_exit = supervisor.next_service_exit() => {
                return Err(service_exit_error(service_exit));
            }
        }
        runtime_status.set_phase("resolving-configuration");

        let has_baseline = installed_baseline.is_some();
        let mut all_mounts: Vec<ww::cell::mount::Mount> = installed_baseline.into_iter().collect();
        // An explicitly mounted, Host-owned ww namespace uses its configured
        // bootstrap. The Host can also publish without mounting that namespace.
        let mut runtime_ns_configs = ns_configs;
        let overlay_publisher = runtime_ns_configs.iter_mut().find(|config| {
            config.name == "ww"
                && !config.bootstrap.is_empty()
                && ipfs::ipns::parse_boot_name(&config.ipns).is_ok_and(|owner| owner == peer_id)
        });
        let mut host_publisher;
        let publisher = match overlay_publisher {
            Some(config) => Some(config),
            None => {
                host_publisher = Self::host_namespace_publisher()?;
                host_publisher.as_mut()
            }
        };
        if let Some(config) = publisher {
            if !config.ipns.is_empty() && ipfs::ipns::parse_boot_name(&config.ipns)? == peer_id {
                if let Some(path) = config.bootstrap_ipfs_path()? {
                    let desired: cid::Cid = path
                        .strip_prefix("/ipfs/")
                        .expect("validated bootstrap path has /ipfs prefix")
                        .parse()
                        .context("parse default ww namespace bootstrap CID")?;
                    let state_dir = dirs::home_dir()
                        .context("default IPNS publication requires a HOME directory")?
                        .join(".ww");
                    let routing = ww::ipns::RoutingClient::new(ipns_routing_url.clone())?;
                    let routing_ready = match routing.probe().await {
                        Ok(()) => true,
                        Err(error) if error.kind() == ww::ipns::RoutingErrorKind::Unsupported => {
                            return Err(anyhow::Error::new(error).context(
                                "default IPNS publication requires Kubo HTTP Routing V1",
                            ));
                        }
                        Err(error) if error.kind() == ww::ipns::RoutingErrorKind::Temporary => {
                            tracing::warn!(
                                "Initial Routing V1 probe failed; default IPNS publication will retry: {error}"
                            );
                            false
                        }
                        Err(error) => {
                            return Err(anyhow::Error::new(error)
                                .context("default IPNS Routing V1 probe failed"));
                        }
                    };
                    let mut publisher =
                        ww::ipns::Publisher::open(keypair.clone(), routing, &state_dir)?;
                    let initial_publish_succeeded = if routing_ready {
                        match publisher.publish(desired).await {
                            Ok(()) => true,
                            Err(error) if ww::ipns::is_temporary_routing_failure(&error) => {
                                tracing::warn!(
                                    "Initial host IPNS publication failed; republisher will retry: {error:#}"
                                );
                                false
                            }
                            Err(error) => {
                                return Err(error).context("initial host IPNS publication failed");
                            }
                        }
                    } else {
                        false
                    };
                    // A gateway can replay an older, still-valid record after PUT.
                    // The configured bootstrap is the publisher's desired binding.
                    config.ipns.clear();
                    supervisor.try_spawn(
                        "ipns-republisher",
                        ww::ipns::Republisher::new(publisher, desired, initial_publish_succeeded),
                    )?;
                }
            }
        }

        // Namespace layers sit between stem (on-chain base) and user mounts.
        if !runtime_ns_configs.is_empty() {
            let resolved = tokio::select! {
                resolved = ww::ns::resolve_namespaces(
                    &runtime_ns_configs,
                    &boot_ipfs_client,
                    &runtime_status,
                ) => resolved.context("Failed to resolve namespace configs")?,
                service_exit = supervisor.next_service_exit() => {
                    return Err(service_exit_error(service_exit));
                }
            };
            for (name, ipfs_path) in &resolved {
                tracing::info!(ns = %name, path = %ipfs_path, "Mounting namespace");
                all_mounts.push(ww::cell::mount::Mount {
                    source: ipfs_path.clone(),
                    target: image::GuestTarget::root(),
                });
            }
        }

        // Append user-specified mounts after namespace layers.
        // User mounts are highest priority — they override everything.
        all_mounts.extend(mounts);

        // Freeze the complete ordered batch once. Deployment replays these
        // retained identities without reopening paths or resolving names again.
        runtime_status.set_phase("resolving-mounts");
        let mount_transaction = filesystem_resources.try_foreground_transaction(
            filesystem_resources.try_logical_io()?,
            &[&deployment_scope],
        )?;
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let mut mount_resolution = Box::pin(installation::startup::resolve(
            &all_mounts,
            has_baseline,
            &boot_ipfs_client,
            &mount_transaction,
            authoritative_source,
            &mut cancel_rx,
        ));
        let (resolved_mounts, provenance) = tokio::select! {
            result = &mut mount_resolution => result?,
            service_exit = supervisor.next_service_exit() => {
                let _ = cancel_tx.send(true);
                if let Err(cleanup_error) = mount_resolution.await {
                    tracing::error!("mount resolution cancelled after service exit: {cleanup_error:#}");
                }
                return Err(service_exit_error(service_exit));
            }
        };
        drop(mount_resolution);
        drop(mount_transaction);
        let mut frozen_mounts = resolved_mounts.mounts;
        let installed_baseline = has_baseline.then(|| frozen_mounts.remove(0));
        let retained_source_roots = resolved_mounts.retained_roots;
        retained_startup_roots.clone_from(&retained_source_roots);
        let staging_setup = filesystem_resources.try_cleanup_transaction(
            filesystem_resources.try_logical_io()?,
            &[&deployment_scope],
        )?;
        let staging_cleanup = staging_setup.try_cleanup_phase()?;
        let staging_scope = deployment_scope.clone();
        let staging_dir = staging_setup
            .run_blocking(cache::FilesystemOperation::ProcessSetup, tempfile::TempDir::new)
            .await?
            .install(|directory| {
                let directory = directory.context("failed to create deployment staging dir")?;
                let path = directory.path().to_owned();
                staging_scope.own_cleanup_from_phase(
                    staging_cleanup,
                    cache::FilesystemOperation::ProcessCleanup,
                    move || directory.close(),
                )?;
                Ok::<_, anyhow::Error>(path)
            })?;
        drop(staging_setup);

        // Host-wide staging cache. ARC charges up to 128 MiB of file content.
        // Cache reads acquire no persistent Kubo pins.
        let pinset_cache = std::sync::Arc::new(
            cache::PinsetCache::new(
                std::sync::Arc::new(ww::deployment::RetainedPinner::new(ipfs_client.clone())),
                128 * 1024 * 1024,
                std::sync::Arc::clone(&filesystem_resources),
            )
            .await
            .context("failed to create PinsetCache")?,
        );

        // Attempt to fetch Kubo's identity so we can bootstrap the in-process
        // Kad client against the local node (Amino DHT /ipfs/kad/1.0.0).
        // Non-fatal: if Kubo is unreachable we still start, just without Kad.
        tracing::debug!("fetching kubo info...");
        let kubo_bootstrap = match ipfs_client.kubo_info().await {
            Ok(info) => parse_kubo_bootstrap(&info),
            Err(e) => {
                tracing::warn!("Could not fetch Kubo identity (Kad DHT will not bootstrap): {e}");
                None
            }
        };

        // Fetch a random sample of Kubo's connected peers to seed the Kad
        // routing table.  Capped at K_VALUE (20) — the Kademlia replication
        // factor and the minimum for a single query to converge.  The
        // automatic bootstrap walk (triggered when entries < K) will
        // discover additional peers if needed.
        tracing::debug!("fetching kubo swarm peers...");
        let kubo_peers: Vec<(libp2p::PeerId, Multiaddr)> = match ipfs_client.swarm_peers().await {
            Ok(raw) => {
                use rand::seq::SliceRandom;
                let mut parsed: Vec<_> = raw
                    .into_iter()
                    .filter_map(|(peer_str, addr_str)| {
                        let peer_id: libp2p::PeerId = peer_str.parse().ok()?;
                        let addr: Multiaddr = addr_str.parse().ok()?;
                        Some((peer_id, addr))
                    })
                    .collect();
                const MAX_KUBO_PEERS: usize = 3; // Seed a few; Kad bootstrap walk finds the rest
                if parsed.len() > MAX_KUBO_PEERS {
                    let mut rng = rand::rng();
                    parsed.shuffle(&mut rng);
                    parsed.truncate(MAX_KUBO_PEERS);
                }
                parsed
            }
            Err(e) => {
                tracing::warn!("Could not fetch Kubo swarm peers: {e}");
                Vec::new()
            }
        };

        tracing::debug!("kubo peers fetched");

        // ---- Thread-per-subsystem runtime (Pingora-inspired) ----
        //
        // Each subsystem gets its own OS thread + single-threaded tokio
        // runtime.  The Host supervisor coordinates shutdown.
        let (swarm_cmd_tx, swarm_cmd_rx) = tokio::sync::mpsc::channel(64);
        let (swarm_ready_tx, swarm_ready_rx) = tokio::sync::oneshot::channel();

        // Swarm thread: libp2p event loop.
        // The libp2p Host is constructed inside the swarm thread so that
        // TCP listeners register with the correct tokio reactor.
        supervisor.try_spawn(
            "swarm",
            ww::services::SwarmService {
                params: ww::services::SwarmServiceParams {
                    listen: listen.clone(),
                    keypair,
                    kubo_bootstrap,
                    kubo_peers,
                },
                cmd_rx: swarm_cmd_rx,
                ready_tx: swarm_ready_tx,
                network_state: network_state.clone(),
            },
        )?;

        // Wait for the swarm thread to construct the host and send back
        // the stream control + network state.
        tracing::debug!("waiting for swarm ready...");
        let swarm_ready = tokio::select! {
            biased;
            ready = swarm_ready_rx => {
                ready
                    .context("swarm thread exited before reporting readiness")?
                    .context("swarm service failed to start")?
            }
            service_exit = supervisor.next_service_exit() => {
                return Err(service_exit_error(service_exit));
            }
        };
        tracing::debug!("swarm ready");
        let network_state = swarm_ready.network_state;
        let stream_control = swarm_ready.stream_control;
        let discovery_dialer = swarm_ready.discovery_dialer;
        // Executor pool: M:N cell scheduling across N worker threads.
        executor_pool_slot = Some(
            ww::services::ExecutorPool::try_new_with_collectors(
                executor_threads,
                supervisor.shutdown_rx(),
                std::sync::Arc::clone(&filesystem_resources),
                executor_metrics,
                fuel_metrics,
            )
            .context("failed to start executor pool")?,
        );
        let executor_pool = executor_pool_slot
            .as_ref()
            .expect("executor pool was just installed");

        // Compilation service: offload component compilation from executor workers.
        let (compile_tx, compile_rx) = tokio::sync::mpsc::channel(64);
        supervisor.try_spawn(
            "compiler",
            ww::services::CompilationService {
                request_rx: compile_rx,
            },
        )?;

        // WAGI HTTP server thread (only when --http-listen is provided).
        if let (Some(addr), Some(registry)) = (http_listen.as_ref(), route_registry.as_ref()) {
            let listen_addr: std::net::SocketAddr = addr
                .parse()
                .context("invalid --http-listen address (expected host:port)")?;
            let listener = std::net::TcpListener::bind(listen_addr)
                .with_context(|| format!("failed to bind --http-listen at {listen_addr}"))?;
            listener
                .set_nonblocking(true)
                .context("failed to configure --http-listen listener")?;
            supervisor.try_spawn(
                "wagi-http",
                ww::services::WagiService {
                    listener,
                    registry: registry.clone(),
                },
            )?;
        }

        runtime_status.set_phase("preparing-deployment");
        let (candidate_rx, _advisory_task) = match stem_contract {
            Some(contract) => {
                let (receiver, task) = atom_advisory_candidates(rpc_url.clone(), ws_url, contract);
                (Some(receiver), Some(task))
            }
            None => (None, None),
        };
        let stem_source: Option<Box<dyn ww::stem::Source>> = if let Some(source) = atom_source {
            Some(Box::new(source))
        } else if let Some(name) = ipns_stem_name {
            let routing = ww::ipns::RoutingClient::new(ipns_routing_url.clone())?;
            match routing.probe().await {
                Ok(()) => {}
                Err(error) if error.kind() == ww::ipns::RoutingErrorKind::Unsupported => {
                    return Err(anyhow::Error::new(error)
                        .context("--ipns-stem requires Kubo HTTP Routing V1"));
                }
                Err(error) if error.kind() == ww::ipns::RoutingErrorKind::Temporary => tracing::warn!(
                    "Initial IPNS Stem Routing V1 probe failed; Source.current() will retry: {error}"
                ),
                Err(error) => {
                    return Err(anyhow::Error::new(error)
                        .context("--ipns-stem Routing V1 probe failed"));
                }
            }
            let state_dir = dirs::home_dir()
                .context("--ipns-stem requires a HOME directory for durable watermark state")?
                .join(".ww");
            Some(Box::new(ww::stem::ipns::Source::new(
                ww::stem::ipns::Config::new(name, ipns_routing_url.clone(), state_dir),
            )?))
        } else {
            None
        };
        let deployment_config = ww::deployment::Config {
            source: stem_source,
            candidates: candidate_rx,
            installed_baseline,
            runtime_engine: executor_pool.runtime_engine(),
            frozen_mounts,
            retained_source_roots,
            ipfs_client: ipfs_client.clone(),
            staging_dir,
            filesystem_host: std::sync::Arc::clone(&filesystem_resources),
            filesystem_scope: deployment_scope.clone(),
        };
        deployment_slot = Some((tokio::select! {
            result = ww::deployment::Deployment::bootstrap(
                deployment_config,
                epoch_tx,
                epoch_rx.clone(),
            ) => result?,
            service_exit = supervisor.next_service_exit() => {
                return Err(service_exit_error(service_exit));
            }
        }, provenance.map(|p| std::sync::Arc::new(installation::startup::Installed::new(p, epoch_rx.clone(), ipfs_client.clone())))));
        let (deployment, provenance) = deployment_slot
            .as_mut()
            .expect("deployment was just installed");
        if let Some(baseline) = provenance {
            baseline.trace();
        }
        let cid_tree = deployment.cid_tree();
        let rooted_epoch = deployment.current_epoch();
        let root_cid = rooted_epoch
            .root
            .as_ref()
            .context("deployment bootstrap returned an unrooted epoch")?;
        let image_path = format!("/ipfs/{root_cid}");
        tracing::debug!(seq = rooted_epoch.seq, root = %image_path, "deployment root resolved");

        let listen_summary = listen
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(",");
        tracing::info!(
            mounts = all_mounts.len(),
            root = %image_path,
            listen = %listen_summary,
            http = http_listen.as_deref().unwrap_or("disabled"),
            admin = with_http_admin.as_deref().unwrap_or("disabled"),
            "Booting environment"
        );

        let cache_policy = match runtime_cache_policy.as_str() {
            "shared" => ww::rpc::CachePolicy::Shared,
            "isolated" => ww::rpc::CachePolicy::Isolated,
            other => anyhow::bail!(
                "invalid --runtime-cache-policy '{}' (expected 'shared' or 'isolated')",
                other
            ),
        };

        let signing_key = std::sync::Arc::new(sk);
        let mut kernel_bootstrap = ww::kernel::Bootstrap::new(
            network_state.clone(),
            swarm_cmd_tx.clone(),
            signing_key,
            stream_control,
            http_dial,
        )
        .with_discovery_dialer(discovery_dialer);
        if let Some(discovery) = discovery {
            kernel_bootstrap = kernel_bootstrap.with_discovery(discovery);
        }
        if let Some(ref registry) = route_registry {
            kernel_bootstrap = kernel_bootstrap.with_route_registry(registry.clone());
        }
        let inputs = ww::kernel::RuntimeInputs::new(
            wasm_debug,
            executor_pool.runtime_engine(),
            compile_tx,
            cache_policy,
            pinset_cache,
            std::sync::Arc::clone(&filesystem_resources),
        ).with_content_client(ipfs_client.clone());
        #[cfg(native_pull)]
        let inputs = inputs.with_container_store(ww::container_store::Settings::from_env()?);
        #[cfg(native_cells)]
        let inputs = inputs.with_native_profile(operator);
        let exit_code = 'generations: loop {
            let inputs = inputs.clone();
            #[cfg(unix)]
            let inputs = {
                let epoch = deployment.current_epoch();
                let guard = authority::EpochGuard { issued_seq: epoch.seq, receiver: epoch_rx.clone() };
                glia_cmd::configure(inputs, provenance.as_ref(), guard,
                    epoch.root.context("unrooted kernel generation")?, _verifying_key).await
            };
            let kernel_launcher = ww::deployment::KernelLauncher::new(
                executor_pool, kernel_identity.clone(), kernel_ready_gate.clone(),
                kernel_bootstrap.clone(), inputs,
            );
            runtime_status.set_phase("starting-kernel");
            let outcome = tokio::select! {
                outcome = deployment.run_generation(&kernel_launcher) => outcome?,
                service_exit = supervisor.next_service_exit() => {
                    tracing::error!(error = %service_exit_error(service_exit), "runtime supervision failed");
                    break 'generations 1;
                }
            };
            match outcome {
                ww::deployment::Outcome::Authoritative { epoch, result } => {
                    match result {
                        Ok(ww::kernel::Outcome::Exited(0)) => break 'generations 0,
                        Ok(ww::kernel::Outcome::Exited(code)) => {
                            tracing::error!(code, epoch, "Kernel generation exited with failure");
                            break 'generations 1;
                        }
                        Ok(ww::kernel::Outcome::StartupFailed(failure)) => {
                            eprintln!("PID0 startup failed: {failure}");
                        }
                        Ok(ww::kernel::Outcome::Terminated) => {
                            tracing::error!(
                                epoch,
                                "Kernel terminated without a deployment replacement"
                            );
                        }
                        Err(error) => tracing::error!(epoch, "Kernel error: {error}"),
                    }
                    let event_code = if epoch == 0 {
                        ww::rpc::graft::KernelEventCode::InitialInitFailed
                    } else {
                        ww::rpc::graft::KernelEventCode::EpochRestartInitFailed
                    };
                    tracing::error!(
                        event_code = event_code as u16,
                        epoch,
                        "Kernel generation failed to initialize"
                    );
                    break 'generations 1;
                }
                ww::deployment::Outcome::Replaced {
                    old_epoch,
                    new_epoch,
                    teardown_elapsed,
                } => {
                    tracing::info!(
                        event_code = ww::rpc::graft::KernelEventCode::GraftSuperseded as u16,
                        intended_seq = old_epoch,
                        live_seq = new_epoch,
                        "Kernel result superseded by newer generation"
                    );
                    tracing::info!(
                        event_code = ww::rpc::graft::KernelEventCode::GenerationReplaced as u16,
                        old_epoch,
                        new_epoch,
                        teardown_ms = teardown_elapsed.as_millis() as u64,
                        "Kernel generation replaced"
                    );
                }
                ww::deployment::Outcome::TeardownTimedOut { epoch, timeout } => {
                    tracing::error!(
                        event_code = ww::rpc::graft::KernelEventCode::TeardownTimeout as u16,
                        epoch,
                        timeout_ms = timeout.as_millis() as u64,
                        "Kernel generation teardown timed out"
                    );
                    break 'generations 1;
                }
            }
        };
        tracing::info!(event_code = ww::rpc::observability::EventCode::KernelExited as u16, code = exit_code, "Kernel exited");

        // Hold the CidTree alive until after guest exits; the outer epilogue
        // closes admission and drains workers/filesystem ownership in order.
        drop(cid_tree);
        Ok(exit_code)
        }
        .await;

        supervisor.close_filesystem_admission();
        if let Some((mut deployment, _provenance)) = deployment_slot.take() {
            deployment.shutdown().await;
        }
        if let Some(executor_pool) = executor_pool_slot.take() {
            executor_pool.shutdown_and_join().await;
        }
        let deployment_cleanup =
            if let Some((scope, owner, finalizer, completion)) = deployment_lifecycle_slot.take() {
                drop(scope);
                drop(owner);
                let finalization = finalizer.run().await;
                let proof = completion.wait().await;
                Some((finalization, proof))
            } else {
                None
            };
        let filesystem_shutdown = supervisor.shutdown_with_result().await;
        drop(telemetry_guard);

        let mut shutdown_errors = Vec::new();
        if let Some((finalization, proof)) = deployment_cleanup {
            if let Err(error) = finalization {
                shutdown_errors.push(format!(
                    "deployment filesystem finalization failed: {error}"
                ));
            }
            if let Err(error) = proof {
                shutdown_errors.push(format!("deployment filesystem completion failed: {error}"));
            }
        }
        if let Err(error) = filesystem_shutdown {
            shutdown_errors.push(format!("Host filesystem shutdown failed: {error}"));
        }
        let outcome = outcome.map_err(|error| {
            if retained_startup_roots.is_empty() {
                error
            } else {
                error.context(format!(
                    "frozen source pins remain retained after startup/deployment failure: {:?}",
                    retained_startup_roots
                ))
            }
        });
        match outcome {
            Ok(exit_code) if shutdown_errors.is_empty() => std::process::exit(exit_code),
            Ok(_) => Err(anyhow::anyhow!(shutdown_errors.join("; "))),
            Err(error) if shutdown_errors.is_empty() => Err(error),
            Err(error) => Err(error.context(format!(
                "ordered shutdown also failed: {}",
                shutdown_errors.join("; ")
            ))),
        }
    }

    /// Publish a wetware environment to IPFS
    async fn push(path: PathBuf, ipfs_url: String) -> Result<()> {
        // An image can contain several named components. Publication does not
        // choose an entrypoint or rewrite the input tree.
        let bin_dir = path.join("bin");
        let mut has_component = false;
        if bin_dir.is_dir() {
            for entry in
                std::fs::read_dir(&bin_dir).context("Failed to read image bin directory")?
            {
                let entry = entry?.path();
                if entry.is_file() && entry.extension().is_some_and(|ext| ext == "wasm") {
                    has_component = true;
                    break;
                }
            }
        }
        if !has_component {
            bail!(
                "No bin/*.wasm file found in: {}\n\
                 \n\
                 Please run 'ww build' first to compile your guest program.",
                path.display()
            );
        }

        println!("Publishing to IPFS...");

        // Add the environment directory to IPFS
        let ipfs_client = ipfs::HttpClient::new(ipfs_url);
        let cid = ipfs_client
            .add_dir(&path)
            .await
            .context("Failed to publish environment to IPFS")?;

        println!("Published to IPFS!");
        println!("CID: {}", cid);
        println!("IPFS path: /ipfs/{}", cid);
        println!("\nTo mount this image on a node:");
        println!("  ww boot /ipfs/{}", cid);

        Ok(())
    }

    /// Refuse legacy OCI imports before network access, export, or runtime loading.
    #[allow(clippy::unused_async)]
    async fn oci_import(_cid: Option<String>, _to_stdout: bool, _ipfs_url: String) -> Result<()> {
        bail!("OCI release import is disabled until authenticated OCI artifacts are available. Current releases do not package oci/image.tar.")
    }

    /// List configured namespaces from ~/.ww/etc/ns/.
    #[allow(clippy::unused_async)]
    async fn ns_list() -> Result<()> {
        ns_cmd::ns_list().await
    }

    /// Add or update a namespace config.
    #[allow(clippy::unused_async)]
    async fn ns_add(name: String, ipns: Option<String>, bootstrap: Option<String>) -> Result<()> {
        ns_cmd::ns_add(name, ipns, bootstrap).await
    }

    /// Remove a namespace config.
    #[allow(clippy::unused_async)]
    async fn ns_remove(name: String) -> Result<()> {
        ns_cmd::ns_remove(name).await
    }

    /// Check the development environment.
    #[allow(clippy::unused_async)]
    async fn doctor() -> Result<()> {
        doctor_cmd::doctor().await
    }
}

fn main() -> Result<std::process::ExitCode> {
    match Cli::parse().command {
        Commands::Run(args) => args.execute(),
        #[cfg(unix)]
        command @ Commands::Glia { .. } => Ok(glia_cmd::exit(
            host_cli(command).map(|()| std::process::ExitCode::SUCCESS),
        )),
        command => host_cli(command).map(|()| std::process::ExitCode::SUCCESS),
    }
}

#[tokio::main]
async fn host_cli(command: Commands) -> Result<()> {
    command.run().await
}

/// Convert a kebab-case or snake_case name to PascalCase.
/// "price-oracle" → "PriceOracle", "foo_bar" → "FooBar", "foo" → "Foo"
fn to_pascal_case(s: &str) -> String {
    s.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// Select this project's artifact from this Cargo invocation, including cached
/// compiler-artifact messages. Never select stale files by directory iteration.
fn built_wasm_artifact(stdout: &[u8], manifest: &Path) -> Result<PathBuf> {
    let mut artifacts = std::collections::BTreeSet::new();
    for line in stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let message: serde_json::Value =
            serde_json::from_slice(line).context("Invalid Cargo JSON output")?;
        if message["reason"] != "compiler-artifact"
            || message["manifest_path"].as_str().map(Path::new) != Some(manifest)
        {
            continue;
        }
        if let Some(filenames) = message["filenames"].as_array() {
            for filename in filenames.iter().filter_map(|value| value.as_str()) {
                let path = PathBuf::from(filename);
                if path.extension().is_some_and(|ext| ext == "wasm") {
                    artifacts.insert(path);
                }
            }
        }
    }
    if artifacts.len() != 1 {
        bail!(
            "Expected exactly one WASM artifact for {}, found {}. Configure a single guest target.",
            manifest.display(),
            artifacts.len()
        );
    }
    Ok(artifacts.into_iter().next().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_release_consumers_refuse_before_network_access() {
        let endpoint = "not a valid URL".to_owned();
        for cid in [None, Some("untrusted-release".to_owned())] {
            for to_stdout in [false, true] {
                let error = Commands::oci_import(cid.clone(), to_stdout, endpoint.clone())
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("OCI release import is disabled"));
            }
        }
    }

    #[test]
    fn build_selects_only_the_current_projects_reported_wasm() {
        let messages = concat!(
            "{\"reason\":\"compiler-artifact\",\"manifest_path\":\"/dependency/Cargo.toml\",\"filenames\":[\"/target/dependency.wasm\"]}\n",
            "{\"reason\":\"compiler-artifact\",\"manifest_path\":\"/project/Cargo.toml\",\"filenames\":[\"/target/guest.wasm\",\"/target/guest.d\"],\"fresh\":true}\n",
            "{\"reason\":\"build-finished\",\"success\":true}\n",
        );
        assert_eq!(
            built_wasm_artifact(messages.as_bytes(), Path::new("/project/Cargo.toml")).unwrap(),
            PathBuf::from("/target/guest.wasm")
        );
    }

    #[test]
    fn build_rejects_missing_and_ambiguous_wasm_artifacts() {
        let manifest = Path::new("/project/Cargo.toml");
        assert!(built_wasm_artifact(b"", manifest).is_err());
        let ambiguous = br#"{"reason":"compiler-artifact","manifest_path":"/project/Cargo.toml","filenames":["/target/a.wasm","/target/b.wasm"]}"#;
        assert!(built_wasm_artifact(ambiguous, manifest).is_err());
        assert!(built_wasm_artifact(b"not JSON", manifest).is_err());
    }

    #[tokio::test]
    async fn wait_for_kubo_ready_times_out_against_unreachable_node() {
        // Point at a closed port; a finite deadline must surface an error
        // (dev fail-fast) rather than hanging, and the message must name the
        // env escape hatch.
        let client = ipfs::HttpClient::new("http://127.0.0.1:1".to_string());
        let start = std::time::Instant::now();
        let err = wait_for_kubo_ready_with(&client, 1)
            .await
            .expect_err("unreachable kubo with a 1s deadline must error");
        // Bounded: the deadline is 1s and backoff is capped, so this returns
        // quickly rather than looping forever.
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "wait should honor the deadline, took {:?}",
            start.elapsed()
        );
        let msg = err.to_string();
        assert!(
            msg.contains(KUBO_WAIT_MAX_SECS_ENV),
            "error should point at the unbounded-wait env override: {msg}"
        );
    }

    #[test]
    fn test_resolve_identity_missing_path_errors_by_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("nonexistent");
        let err = Commands::resolve_identity(Some(missing.as_path()), false).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("requires a persistent identity by default"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains("ww keygen --output PATH"),
            "missing keygen remediation in error: {msg}"
        );
        assert!(
            msg.contains("--insecure-ephemeral"),
            "missing explicit insecure bypass hint in error: {msg}"
        );
    }

    #[test]
    fn test_resolve_identity_ephemeral_when_missing_and_allowed() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("nonexistent");
        let (_, _, source) = Commands::resolve_identity(Some(missing.as_path()), true).unwrap();
        assert_eq!(source, "ephemeral");
    }

    #[test]
    fn test_resolve_identity_loads_existing() {
        let dir = tempfile::TempDir::new().unwrap();
        let id_path = dir.path().join("identity");
        // Write a known key.
        let sk = ww::keys::generate().unwrap();
        installation::persist_identity(&id_path, &sk).unwrap();

        let (loaded_sk, _, source) =
            Commands::resolve_identity(Some(id_path.as_path()), false).unwrap();
        assert_eq!(source, "file");
        assert_eq!(loaded_sk.verifying_key(), sk.verifying_key());
    }

    #[test]
    fn test_resolve_identity_existing_file_wins_over_ephemeral_flag() {
        let dir = tempfile::TempDir::new().unwrap();
        let id_path = dir.path().join("identity");
        let sk = ww::keys::generate().unwrap();
        installation::persist_identity(&id_path, &sk).unwrap();

        let (loaded_sk, _, source) =
            Commands::resolve_identity(Some(id_path.as_path()), true).unwrap();
        assert_eq!(source, "file");
        assert_eq!(loaded_sk.verifying_key(), sk.verifying_key());
    }

    #[test]
    fn boot_preserves_bare_startup_and_ordered_mounts() {
        let cid = "bafkreibm6jg3ux5quy7flfgn5gmxk5ubm6yur3apcu3to3d6tmjzptm2ye";
        let ipfs_path = format!("/ipfs/{cid}/config:/etc");
        let sources = [
            cid,
            "./override:/etc",
            &ipfs_path,
            "/ipns/12D3KooWGuR5BdSqp23UeoeesuwYwW3ebQ9rZ8aVwfWEDU8kvCYJ/app",
        ];
        for mounts in [&[][..], &sources[..]] {
            let cli = Cli::try_parse_from(["ww", "boot"].into_iter().chain(mounts.iter().copied()))
                .unwrap();
            let Commands::Boot(args) = cli.command else {
                panic!("expected foreground startup");
            };
            assert_eq!(args.mounts, mounts);
        }
    }

    #[test]
    fn run_requires_source_and_preserves_guest_arguments() {
        assert!(Cli::try_parse_from(["ww", "run"]).is_err());
        assert!(Cli::try_parse_from(["ww", "run", "--fhs-root", "/opt/ww", "."]).is_err());
        let cli = Cli::try_parse_from(["ww", "run", "./tool", "--help", "--", "", "-v"]).unwrap();
        let Commands::Run(args) = cli.command else {
            panic!("expected run")
        };
        assert_eq!(args.argv, ["./tool", "--help", "--", "", "-v"]);
    }

    #[test]
    fn startup_requires_one_root_separate_from_overlays() {
        let config = tempfile::tempdir().unwrap();
        let directory = config.path().join("etc/ns");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("demo"),
            "bootstrap=bafkreigh2akiscaildcw453gm7nmiv5df6b5u3rtmw3klhyxqqzkjureme\n",
        )
        .unwrap();
        let roots = [config.path().to_path_buf()];
        assert!(Commands::startup_namespaces(&[], &roots, false, false).is_err());
        assert_eq!(
            Commands::startup_namespaces(&[], &roots, false, true)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn explicit_root_selectors_conflict_before_discovery() {
        let cid = "bafybeib2uokf3qczq2liemzd5rdvyuzyyl2g7c4sqvuxg7vrodwhbk7lru"
            .parse()
            .unwrap();
        let missing = Some(PathBuf::from("/missing"));
        for (fhs, image, stem) in [
            (missing.clone(), Some(cid), false),
            (missing, None, true),
            (None, Some(cid), true),
        ] {
            let error = Commands::startup_mounts(&[], fhs, image, stem).unwrap_err();
            assert!(error.to_string().contains("select only one root source"));
        }
        let (root, _) = Commands::startup_mounts(&[], None, Some(cid), false).unwrap();
        assert_eq!(root.unwrap().source, format!("/ipfs/{cid}"));
        let (root, _) = Commands::startup_mounts(&[], None, None, true).unwrap();
        assert!(root.is_none());
    }

    #[test]
    fn daemon_serializes_explicit_root_and_rejects_conflicting_selectors() {
        let home = tempfile::tempdir().unwrap();
        let identity = home.path().join("identity");
        ww::keys::save(&ww::keys::generate().unwrap(), &identity).unwrap();
        let cid = "bafybeib2uokf3qczq2liemzd5rdvyuzyyl2g7c4sqvuxg7vrodwhbk7lru";
        let parse = |extra: &[&str]| {
            let args = [
                "ww",
                "boot",
                "--identity",
                identity.to_str().unwrap(),
                "--root-cid",
                cid,
            ];
            let cli = Cli::try_parse_from(args.into_iter().chain(extra.iter().copied())).unwrap();
            let Commands::Boot(boot) = cli.command else {
                panic!("expected boot command");
            };
            boot.service_argv(home.path())
        };
        let argv = parse(&[]).unwrap();
        assert!(argv.windows(2).any(|pair| pair == ["--root-cid", cid]));
        assert!(!argv.iter().any(|arg| arg == "--fhs-root"));
        let error = parse(&["--fhs-root", "/missing"]).unwrap_err();
        assert!(error.to_string().contains("select only one root source"));
    }

    #[tokio::test]
    async fn invalid_local_source_fails_before_identity_or_kubo() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, b"not a directory").unwrap();
        for (source, expected) in [
            (root.path().join("missing"), "inspect local mount source"),
            (file, "root mount requires a directory"),
        ] {
            let cli = Cli::try_parse_from([
                "ww",
                "boot",
                source.to_str().unwrap(),
                "--fhs-root",
                root.path().to_str().unwrap(),
                "--ipfs-url",
                "http://127.0.0.1:1",
            ])
            .unwrap();
            let error = cli.command.run().await.unwrap_err();
            assert!(error.to_string().contains(expected), "{error:#}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn startup_rejects_local_symlink() {
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(root.path(), &link).unwrap();
        let mounts =
            ww::cell::mount::parse_args(&[format!("{}:/etc/app", link.display())]).unwrap();
        let error = Commands::startup_namespaces(&mounts, &[], false, false).unwrap_err();
        assert!(
            error.to_string().contains("symlinks are not allowed"),
            "{error:#}"
        );
    }

    #[test]
    fn startup_counts_authoritative_head_against_operation_bound() {
        let root = tempfile::tempdir().unwrap();
        let mut mounts =
            ww::cell::mount::parse_args(&vec![format!("{}:/etc/app", root.path().display()); 128])
                .unwrap();
        assert!(Commands::startup_namespaces(&mounts, &[], false, true).is_err());
        assert!(Commands::startup_namespaces(&mounts, &[], true, false).is_err());
        mounts.pop();
        assert!(Commands::startup_namespaces(&mounts, &[], true, false).is_ok());
        assert!(Commands::startup_namespaces(&mounts, &[], true, true).is_err());
        assert!(Commands::startup_namespaces(&mounts, &[], false, true).is_ok());
    }

    #[test]
    fn baseline_discovery_uses_only_the_installed_fhs() {
        let home = tempfile::tempdir().unwrap();
        assert!(Commands::installed_baseline_mount(None, Some(home.path()))
            .unwrap()
            .is_none());
        let fhs = home.path().join(".ww/fhs");
        std::fs::create_dir_all(&fhs).unwrap();
        std::fs::write(home.path().join(".ww/identity"), b"private").unwrap();
        let baseline = Commands::installed_baseline_mount(None, Some(home.path()))
            .unwrap()
            .unwrap();
        assert_eq!(baseline.source, fhs.to_str().unwrap());
        assert!(baseline.is_root());
        assert!(Commands::startup_namespaces(&[], &[], false, true).is_ok());
        assert!(
            Commands::installed_baseline_mount(Some(fhs.join("missing")), Some(home.path()))
                .is_err()
        );
        assert!(Commands::installed_baseline_mount(
            Some(PathBuf::from("relative")),
            Some(home.path())
        )
        .is_err());
    }

    #[test]
    fn baseline_rejects_private_ancestors_after_path_normalization() {
        let home = tempfile::tempdir().unwrap();
        let fhs = home.path().join(".ww/fhs");
        std::fs::create_dir_all(&fhs).unwrap();
        let error = Commands::installed_baseline_mount(Some(fhs.join("..")), Some(home.path()))
            .unwrap_err();
        assert!(error.to_string().contains("private installation state"));
    }

    #[cfg(unix)]
    #[test]
    fn baseline_rejects_a_symlink_root() {
        let home = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ww")).unwrap();
        std::os::unix::fs::symlink(source.path(), home.path().join(".ww/fhs")).unwrap();
        assert!(Commands::installed_baseline_mount(None, Some(home.path())).is_err());
    }

    #[test]
    fn positional_directories_do_not_supply_host_namespaces() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("etc/ns")).unwrap();
        std::fs::write(root.path().join("etc/ns/invalid"), "bootstrap=not-a-cid\n").unwrap();
        for suffix in ["", ":/etc/app"] {
            let mounts =
                ww::cell::mount::parse_args(&[format!("{}{suffix}", root.path().display())])
                    .unwrap();
            assert!(Commands::startup_namespaces(&mounts, &[], false, true)
                .unwrap()
                .is_empty());
        }
    }

    fn parse_boot_admin_addr(args: &[&str]) -> String {
        match Cli::try_parse_from(args)
            .expect("parse boot command")
            .command
        {
            Commands::Boot(BootArgs {
                with_http_admin, ..
            }) => with_http_admin,
            _ => panic!("expected boot command"),
        }
    }

    #[test]
    fn boot_rejects_invalid_http_grant_at_parse_time() {
        let error = Cli::try_parse_from(["ww", "boot", "--http-dial", "example.com:65536"])
            .err()
            .expect("out-of-range port");
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    }

    #[test]
    fn boot_admin_defaults_to_localhost() {
        assert_eq!(parse_boot_admin_addr(&["ww", "boot"]), "127.0.0.1:2026");
    }

    #[test]
    fn atom_configuration_requires_explicit_chain_id() {
        for command in [
            &["ww", "boot"][..],
            &["ww", "image", "check"],
            &["ww", "daemon", "install"],
        ] {
            let atom = ["--stem", "0x0000000000000000000000000000000000000000"];
            let without_chain_id = command.iter().chain(&atom);
            let error = Cli::try_parse_from(without_chain_id.clone()).err().unwrap();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument
            );
            assert!(Cli::try_parse_from(without_chain_id.chain(&["--chain-id", "1"])).is_ok());
        }
    }

    #[test]
    fn legacy_daemon_depth_flag_only_applies_without_atom() {
        let legacy = ["ww", "boot", "--confirmation-depth", "6"];
        assert!(Cli::try_parse_from(legacy).is_ok());
        let atom = [
            "--stem",
            "0x0000000000000000000000000000000000000000",
            "--chain-id",
            "1",
        ];
        let error = Cli::try_parse_from(legacy.iter().chain(&atom))
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn atom_and_ipns_stems_are_mutually_exclusive() {
        let error = Cli::try_parse_from([
            "ww",
            "boot",
            "--stem",
            "0x0000000000000000000000000000000000000000",
            "--ipns-stem",
            "12D3KooWGuR5BdSqp23UeoeesuwYwW3ebQ9rZ8aVwfWEDU8kvCYJ",
        ])
        .err()
        .expect("Atom and IPNS Stem options must conflict");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn boot_admin_off_disables_case_insensitively() {
        for value in ["off", "OFF", " Off "] {
            let configured = parse_boot_admin_addr(&["ww", "boot", "--with-http-admin", value]);
            assert_eq!(admin_listen_addr(configured), None, "{value}");
        }
    }

    #[test]
    fn boot_cli_accepts_explicit_fhs_root_without_changing_mount_priority() {
        let command = Cli::try_parse_from([
            "ww",
            "boot",
            "./override:/boot/kernel.wasm",
            "--fhs-root",
            "/opt/wetware/fhs",
        ])
        .unwrap()
        .command;
        let Commands::Boot(BootArgs {
            mounts, fhs_root, ..
        }) = command
        else {
            panic!("expected boot");
        };
        assert_eq!(mounts, ["./override:/boot/kernel.wasm"]);
        assert_eq!(fhs_root, Some(PathBuf::from("/opt/wetware/fhs")));
    }

    fn parse_boot_discover(endpoint_args: &[&str]) -> Option<String> {
        let args = ["ww", "boot"]
            .into_iter()
            .chain(endpoint_args.iter().copied());
        let Commands::Boot(BootArgs { discover, .. }) = Cli::try_parse_from(args)
            .expect("parse boot discovery")
            .command
        else {
            panic!("expected boot command");
        };
        discover
    }

    #[test]
    fn boot_discovery_cli_preserves_presence_gated_raw_override() {
        assert_eq!(parse_boot_discover(&[]), None);
        assert_eq!(
            parse_boot_discover(&["--discover", "239.1.2.3:1234"]),
            Some("239.1.2.3:1234".to_owned())
        );
        assert_eq!(
            parse_boot_discover(&["--discover", "off"]),
            Some("off".to_owned())
        );
        // Invalid explicit and environment values are parsed by Host
        // resolution only after effective component presence is established.
        assert_eq!(
            parse_boot_discover(&["--discover", "invalid"]),
            Some("invalid".to_owned())
        );
    }

    #[test]
    fn healthcheck_cli_supports_readiness_and_revision_checks() {
        let command = Cli::try_parse_from([
            "ww",
            "healthcheck",
            "--admin",
            "127.0.0.1:3030",
            "--ready",
            "--expect-git-sha",
            "0123456789abcdef",
            "--require-cache-enabled",
            "--require-cache-warm",
            "--timeout-secs",
            "7",
        ])
        .expect("parse healthcheck command")
        .command;

        match command {
            Commands::Healthcheck {
                admin,
                ready,
                expect_git_sha,
                require_cache_enabled,
                require_cache_warm,
                timeout_secs,
            } => {
                assert_eq!(admin, "127.0.0.1:3030");
                assert!(ready);
                assert_eq!(expect_git_sha.as_deref(), Some("0123456789abcdef"));
                assert!(require_cache_enabled);
                assert!(require_cache_warm);
                assert_eq!(timeout_secs, 7);
            }
            _ => panic!("expected healthcheck command"),
        }
    }

    #[tokio::test]
    async fn admin_get_parses_status_and_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let address = listener.local_addr().expect("test listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = [0u8; 512];
            let count = socket.read(&mut request).await.expect("read request");
            assert!(String::from_utf8_lossy(&request[..count]).starts_with("GET /healthz "));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n")
                .await
                .expect("write response");
        });

        let (status, body) = Commands::admin_get(&address.to_string(), "/healthz", 2)
            .await
            .expect("admin GET");
        assert_eq!(status, 200);
        assert_eq!(body, "ok\n");
        server.await.expect("test server");
    }

    #[test]
    fn healthcheck_version_validation_rejects_cache_fallback() {
        Commands::validate_version(
            r#"{"git_sha":"abc","wasmtime_cache_state":"enabled","wasmtime_cache_hits_total":0,"wasmtime_cache_stores_total":1}"#,
            Some("abc"),
            true,
            false,
        )
        .expect("enabled cache and matching revision");

        let error = Commands::validate_version(
            r#"{"git_sha":"abc","wasmtime_cache_state":"fallback","wasmtime_cache_hits_total":0,"wasmtime_cache_stores_total":0}"#,
            Some("abc"),
            true,
            false,
        )
        .expect_err("fallback cache must fail");
        assert!(format!("{error:#}").contains("state=fallback"));

        let error = Commands::validate_version(
            r#"{"git_sha":"abc","wasmtime_cache_state":"enabled","wasmtime_cache_hits_total":0,"wasmtime_cache_stores_total":0}"#,
            Some("abc"),
            true,
            false,
        )
        .expect_err("idle cache must fail after runtime readiness");
        assert!(format!("{error:#}").contains("no hits or stores"));

        Commands::validate_version(
            r#"{"git_sha":"abc","wasmtime_cache_state":"enabled","wasmtime_cache_hits_total":1,"wasmtime_cache_stores_total":0}"#,
            Some("abc"),
            false,
            true,
        )
        .expect("a cache hit proves a warm cache");

        let error = Commands::validate_version(
            r#"{"git_sha":"abc","wasmtime_cache_state":"enabled","wasmtime_cache_hits_total":0,"wasmtime_cache_stores_total":1}"#,
            Some("abc"),
            false,
            true,
        )
        .expect_err("a first-process store does not prove cross-process persistence");
        assert!(format!("{error:#}").contains("require-cache-warm"));

        let error = Commands::validate_version(
            r#"{"git_sha":"abc","wasmtime_cache_state":"disabled","wasmtime_cache_hits_total":1,"wasmtime_cache_stores_total":0}"#,
            Some("abc"),
            false,
            true,
        )
        .expect_err("a warm-cache check still requires an enabled cache");
        assert!(format!("{error:#}").contains("state=disabled"));
    }

    #[test]
    fn default_fhs_refuses_unowned_legacy_status() {
        let home = tempfile::tempdir().unwrap();
        let ww_dir = home.path().join(".ww");
        let path = ww_dir.join("std/status/bin/status.wasm");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"custom legacy status").unwrap();
        assert!(installation::installed_fhs(&ww_dir).is_err());
        assert!(!ww_dir.join("fhs").exists());
        assert_eq!(std::fs::read(path).unwrap(), b"custom legacy status");
    }
}
