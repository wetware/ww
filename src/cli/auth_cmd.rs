//! One authenticated user Terminal session per invocation.
use crate::client_transport::{dial, SETUP_TIMEOUT};
use anyhow::{anyhow, bail, ensure, Context, Result};
use authority::{
    auth_capnp::{terminal, LoginStatus},
    call_failure_code, CallFailureCode,
};
use futures::StreamExt;
use libp2p::{identity::Keypair, swarm::DialError, Multiaddr, PeerId};
use libp2p_stream::OpenStreamError;
use std::{fmt::Write, num::NonZeroU16, path::PathBuf};
use tokio::time::timeout;
use ww::system_capnp::membrane;

#[derive(clap::Subcommand)]
pub(super) enum AuthAction {
    /// Authenticate and verify the Host identity in the session grant.
    Check(LocalHost),
}

#[derive(clap::Args)]
pub(super) struct LocalHost {
    /// Local Host TCP port on 127.0.0.1.
    #[arg(long, default_value = "2025")]
    port: NonZeroU16,
}

pub(super) enum Operation {
    Check,
    Stat,
}

type Terminal = terminal::Client<membrane::Owned>;

fn local_key() -> Result<Keypair> {
    let home =
        PathBuf::from(std::env::var_os("HOME").context("set HOME to locate ~/.ww/identity")?);
    ensure!(
        home.is_absolute(),
        "HOME must be absolute to locate ~/.ww/identity"
    );
    let path = home.join(".ww/identity");
    let key = ww::keys::load(path.to_str().context("identity path is not UTF-8")?).context(
        "cannot load ~/.ww/identity. Check the local Host identity and file permissions",
    )?;
    ww::keys::to_libp2p(&key)
}

impl LocalHost {
    pub(super) async fn invoke(self, operation: Operation) -> Result<()> {
        let key = local_key()?;
        // Local pinning and login use the same persistent principal. Neither
        // the admin endpoint nor the server supplies the expected PeerID.
        let pin = key.public().to_peer_id();
        let address = format!("/ip4/127.0.0.1/tcp/{}", self.port).parse()?;
        let mut swarm = timeout(SETUP_TIMEOUT, dial(address, pin))
            .await
            .context("Host unavailable. Connection timed out. Check ww boot and --port")?
            .map_err(|error| self.dial_error(pin, error))?;
        let mut control = swarm.behaviour().new_control();
        let client = async {
            let stream = timeout(SETUP_TIMEOUT, rpc::user_terminal::open(&mut control, pin))
                .await
                .context("transport failure opening the user Terminal. Check Host readiness")?
                .map_err(|error| match error {
                    OpenStreamError::UnsupportedProtocol(_) => anyhow!(
                        "user Terminal unavailable. Check /boot/auth.wasm and Host support for {}",
                        rpc::user_terminal::PROTOCOL
                    ),
                    _ => anyhow!(error).context("transport failure opening the user Terminal"),
                })?;
            let vat = rpc::vat_dial::connect(stream);
            run_session(vat, pin, key, operation, tokio::signal::ctrl_c()).await
        };
        let output = tokio::task::LocalSet::new().run_until(async {
            tokio::select! {
                result = client => result,
                _ = async { while swarm.next().await.is_some() {} } => bail!("transport failure. The Host connection stopped"),
            }
        }).await?;
        println!("{output}");
        Ok(())
    }

    fn dial_error(&self, pin: PeerId, error: anyhow::Error) -> anyhow::Error {
        match error.downcast_ref::<DialError>() {
            Some(DialError::WrongPeerId { obtained, .. }) => anyhow!(
                "Host identity mismatch. Expected {pin}, received {obtained}. Check ~/.ww/identity and --port"
            ),
            Some(DialError::Transport(errors))
                if !errors.iter().any(|(_, cause)| handshake_failed(cause)) =>
            {
                error.context(format!(
                    "Host unavailable at 127.0.0.1:{}. Check ww boot and --port", self.port
                ))
            }
            _ => error.context("transport failure connecting to the local Host. Check the libp2p TCP port"),
        }
    }
}

// A TCP refusal and a failed protocol handshake both arrive as Transport.
// Recognize the typed handshake errors without parsing libp2p diagnostics.
fn handshake_failed(mut error: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if error.is::<libp2p::noise::Error>()
            || error.is::<libp2p::core::upgrade::NegotiationError>()
        {
            return true;
        }
        let Some(next) = error.source() else {
            return false;
        };
        error = next;
    }
}

async fn run_session(
    mut vat: rpc::vat_dial::VatDial<Terminal>,
    pin: PeerId,
    key: Keypair,
    operation: Operation,
    interrupt: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<String> {
    // Cancel only the request. Keep the driver and swarm alive until the
    // managed disconnect finishes, including on timeout and Ctrl-C.
    let response = tokio::select! {
        biased;
        signal = interrupt => signal.context("listen for Ctrl-C")
            .and(Err(anyhow!("user Terminal request cancelled"))),
        result = timeout(SETUP_TIMEOUT, login_and_graft(vat.bootstrap, pin, key, operation)) =>
            result.context("user Terminal timed out. Check the Host and its policy").flatten(),
    };
    let cleanup = vat.driver.shutdown_and_join().await;
    let output = response?;
    cleanup
        .context("join user Terminal RPC driver")?
        .context("transport failure closing the user Terminal")?;
    Ok(output)
}

async fn login_and_graft(
    terminal: Terminal,
    pin: PeerId,
    key: Keypair,
    operation: Operation,
) -> Result<String> {
    let mut request = terminal.login_request();
    request
        .get()
        .set_signer(authority::user_terminal_signer(&pin, key));
    let response = request
        .send()
        .promise
        .await
        .map_err(|e| rpc_error("Terminal.login", e))?;
    let login = response.get()?;
    check_login(
        login
            .get_status()
            .context("unknown user Terminal login status")?,
    )?;
    ensure!(
        login.has_session(),
        "invalid user Terminal reply. Login granted without a session"
    );
    let response = login
        .get_session()?
        .graft_request()
        .send()
        .promise
        .await
        .map_err(|e| rpc_error("Membrane.graft", e))?;
    let grant = response.get()?;
    ensure!(
        grant.get_peer_id()? == pin.to_bytes(),
        "Host identity mismatch in session grant. Check the Host policy and ~/.ww/identity"
    );
    if matches!(operation, Operation::Check) {
        return Ok(format!("Authenticated to Host {pin}"));
    }

    ensure!(
        grant.has_stat(),
        "authenticated session lacks Stat. Ask the Host operator to grant Stat"
    );
    let response = grant
        .get_stat()?
        .snapshot_request()
        .send()
        .promise
        .await
        .map_err(|e| rpc_error("Stat.snapshot", e))?;
    let result = response.get()?;
    ensure!(
        result.has_stat(),
        "invalid Stat.snapshot reply. Missing node statistics"
    );
    let snapshot = result.get_stat()?;
    let mut output = format!(
        "Host {pin}\nConnected peers {}",
        snapshot.get_connected_peer_count()
    );
    for bytes in snapshot.get_listen_addrs()? {
        let address =
            Multiaddr::try_from(bytes?.to_vec()).context("invalid Stat listen address")?;
        write!(output, "\nListen {}", address.to_string().escape_debug())?;
    }
    Ok(output)
}

const STALE: &str = "stale epoch. The Host generation changed. Run the command again";

fn check_login(status: LoginStatus) -> Result<()> {
    match status {
        LoginStatus::Granted => Ok(()),
        LoginStatus::Denied => {
            bail!("authentication denied. Check that the Host policy admits ~/.ww/identity")
        }
        LoginStatus::StaleEpoch => bail!(STALE),
        LoginStatus::BackendUnavailable => {
            bail!("authentication policy unavailable. Check /boot/auth.wasm and Host logs")
        }
        LoginStatus::TimedOut => bail!("authentication timed out. Check Host and policy readiness"),
        LoginStatus::Overloaded => bail!("user Terminal is busy. Retry later"),
        LoginStatus::InvalidProof => {
            bail!("authentication proof rejected. Check Host and client protocol versions")
        }
        LoginStatus::InvalidRequest | LoginStatus::Uninitialized => {
            bail!("invalid login exchange. Check Host and client protocol versions")
        }
    }
}

fn rpc_error(method: &str, error: capnp::Error) -> anyhow::Error {
    match call_failure_code(&error) {
        Some(CallFailureCode::StaleEpoch) => anyhow!(STALE),
        Some(CallFailureCode::PermissionDenied) => {
            anyhow!("{method} denied. Check the session's method grants")
        }
        Some(CallFailureCode::TargetRevoked) => anyhow!("{method} revoked. Run the command again"),
        None if error.kind == capnp::ErrorKind::Disconnected => {
            anyhow!("transport failure during {method}. Check the Host connection and readiness")
        }
        None => anyhow!("{method} failed. Check Host and policy logs"),
    }
}

#[cfg(test)]
mod tests;
