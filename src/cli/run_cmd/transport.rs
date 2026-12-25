//! Resolve the trusted Host pin for explicit delegated command grants.
use anyhow::{bail, ensure, Context, Result};
use libp2p::multiaddr::Protocol;
use libp2p::{Multiaddr, PeerId};
use std::env::VarError;

pub(super) struct Host {
    pub(super) peer: PeerId,
}

// Read the legacy default when no explicit Host pin is configured.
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
        Ok(Self { peer })
    }
}
