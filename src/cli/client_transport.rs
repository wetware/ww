//! Shared authenticated dialing. Each caller selects its own service and signer.
use anyhow::{ensure, Result};
use futures::StreamExt;
use libp2p::swarm::{dial_opts::DialOpts, SwarmEvent};
use libp2p::{Multiaddr, PeerId, Swarm, SwarmBuilder};
use std::time::Duration;

pub(super) const SETUP_TIMEOUT: Duration = Duration::from_secs(30);

/// The swarm has its own ephemeral key. It never receives the login credential.
pub(super) async fn dial(
    address: Multiaddr,
    pin: PeerId,
) -> Result<Swarm<libp2p_stream::Behaviour>> {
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
    swarm.dial(DialOpts::peer_id(pin).addresses(vec![address]).build())?;
    loop {
        match swarm.select_next_some().await {
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                ensure!(peer_id == pin, "unexpected Host peer ID");
                return Ok(swarm);
            }
            SwarmEvent::OutgoingConnectionError { error, .. } => return Err(error.into()),
            _ => {}
        }
    }
}
