//! Acquire a command grant from the operator-pinned Host.
use super::{RunArgs, SETUP_TIMEOUT};
use anyhow::{bail, ensure, Context, Result};
use authority::auth_capnp;
use futures::StreamExt;
use libp2p::identity::Keypair;
use libp2p::multiaddr::Protocol;
use libp2p::swarm::{dial_opts::DialOpts, SwarmEvent};
use libp2p::{Multiaddr, PeerId, SwarmBuilder};
use rpc::vat_dial::VatDial;
use std::cell::Cell;
use std::env::VarError;
use std::path::Path;
use std::process::ExitCode;
use ww::system_capnp::membrane;

pub(super) struct Host {
    address: Multiaddr,
    pub(super) peer: PeerId,
}

// Read each default independently. A delegated socket needs only the Host pin.
fn default_setting(file: &str, expected: &str) -> Result<String> {
    let home = dirs::home_dir().context("cannot determine HOME")?;
    ensure!(home.is_absolute(), "HOME must be absolute");
    let root = home.join(".ww");
    if ww::upgrade::storage::exists(&root)? {
        ww::upgrade::storage::directory(&root)?;
    }
    let saved = ww::upgrade::storage::read_record(&root.join(file))?;
    if saved.is_none() && file == "command-host" {
        if let Some(grant) = crate::installation::WelcomeGrant::read(&root)? {
            return grant.address();
        }
    }
    let bytes = saved.with_context(|| {
        format!("launch denied: one-time setup: save {expected} in ~/.ww/{file}")
    })?;
    let value = std::str::from_utf8(&bytes)
        .with_context(|| format!("~/.ww/{file} must be UTF-8"))?
        .trim();
    ensure!(
        !value.is_empty() && !value.contains(['\n', '\r']),
        "expected {expected} on one line in ~/.ww/{file}"
    );
    Ok(value.to_owned())
}

impl Host {
    pub(super) fn configured() -> Result<Self> {
        let (value, source) = match std::env::var("WW_COMMAND_HOST") {
            Err(VarError::NotPresent) => (
                default_setting(
                    "command-host",
                    "a trusted Host multiaddr ending in /p2p/<PeerID>",
                )?,
                "~/.ww/command-host",
            ),
            value => (
                value.context("WW_COMMAND_HOST must be UTF-8")?,
                "WW_COMMAND_HOST",
            ),
        };
        let mut address: Multiaddr = value
            .parse()
            .with_context(|| format!("invalid multiaddr in {source}"))?;
        let Some(Protocol::P2p(peer)) = address.pop() else {
            bail!("{source} must end in /p2p/<PeerID>");
        };
        ensure!(!address.is_empty(), "{source} lacks a transport address");
        Ok(Self { address, peer })
    }

    pub(super) async fn invoke(self, args: RunArgs) -> Result<ExitCode> {
        let identity = match std::env::var("WW_COMMAND_IDENTITY") {
            Err(VarError::NotPresent) => {
                let path =
                    default_setting("command-identity", "the absolute path to the recipient key")?;
                ensure!(
                    Path::new(&path).is_absolute(),
                    "~/.ww/command-identity must contain an absolute recipient key path"
                );
                path
            }
            value => value.context("WW_COMMAND_IDENTITY must be UTF-8")?,
        };
        let key = ww::keys::to_libp2p(&ww::keys::load(&identity)?)?;
        let mut swarm = SwarmBuilder::with_new_identity()
            .with_tokio()
            .with_tcp(
                Default::default(),
                libp2p::noise::Config::new,
                libp2p::yamux::Config::default,
            )?
            .with_quic()
            .with_behaviour(|_| libp2p_stream::Behaviour::new())?
            .build();
        let mut control = swarm.behaviour().new_control();
        swarm
            .dial(
                DialOpts::peer_id(self.peer)
                    .addresses(vec![self.address])
                    .build(),
            )
            .context("authenticate command Host")?;
        tokio::time::timeout(SETUP_TIMEOUT, async {
            loop {
                match swarm.select_next_some().await {
                    SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                        ensure!(peer_id == self.peer, "unexpected command Host peer ID");
                        return Ok(());
                    }
                    SwarmEvent::OutgoingConnectionError { error, .. } => {
                        return Err(anyhow::Error::from(error).context("authenticate command Host"));
                    }
                    _ => {}
                }
            }
        })
        .await
        .context("timed out authenticating command Host")??;

        let invoke = async {
            let (vat, grant) =
                tokio::time::timeout(SETUP_TIMEOUT, login(&mut control, self.peer, key))
                    .await
                    .context("command grant login timed out")??;
            args.run(grant, self.peer, vat.driver).await
        };
        tokio::select! {
            result = invoke => result,
            _ = async { while swarm.next().await.is_some() {} } => bail!("command transport stopped"),
        }
    }
}

type CommandTerminal = auth_capnp::terminal::Client<membrane::Owned>;

async fn login(
    control: &mut libp2p_stream::Control,
    peer: PeerId,
    key: Keypair,
) -> Result<(VatDial<CommandTerminal>, membrane::Client)> {
    let stream = control
        .open_stream(peer, rpc::vat_protocol("command")?)
        .await
        .context("open command grant service on the authenticated Host")?;
    let vat = rpc::vat_dial::connect::<_, CommandTerminal>(stream);
    let mut req = vat.bootstrap.login_request();
    req.get()
        .set_signer(capnp_rpc::new_client(RecipientSigner(Cell::new(Some(key)))));
    let response = req.send().promise.await.context("command grant login")?;
    let login = response.get()?;
    let status = login.get_status()?;
    ensure!(
        status == auth_capnp::LoginStatus::Granted && login.has_session(),
        "launch denied: command login returned {status:?}"
    );
    Ok((vat, login.get_session()?))
}

/// The authenticated Terminal receives one signature in the Terminal domain.
struct RecipientSigner(Cell<Option<Keypair>>);

impl auth_capnp::signer::Server for RecipientSigner {
    async fn sign(
        self: capnp::capability::Rc<Self>,
        params: auth_capnp::signer::SignParams,
        mut results: auth_capnp::signer::SignResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let payload = [
            params.get_nonce().to_be_bytes(),
            params.get_epoch_seq().to_be_bytes(),
        ]
        .concat();
        let key = self
            .0
            .take()
            .ok_or_else(|| capnp::Error::failed("command signer already used".into()))?;
        let domain = auth::SigningDomain::terminal_membrane();
        let envelope = libp2p::core::SignedEnvelope::new(
            &key,
            domain.as_str().into(),
            domain.payload_type().to_vec(),
            payload,
        )
        .map_err(|error| capnp::Error::failed(error.to_string()))?;
        results.get().set_sig(&envelope.into_protobuf_encoding());
        Ok(())
    }
}
