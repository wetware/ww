//! StreamDialer capability: open outgoing libp2p subprotocol streams to remote peers.
//!
//! The `StreamDialer` capability lets a guest open a libp2p stream to a specific peer
//! on a named subprotocol. The host opens the stream and returns a bidirectional
//! `ByteStream` capability — the guest reads/writes whatever wire protocol it
//! wants directly.

pub(crate) mod pumps;

use authority::{system_capnp, EpochGuard};
use capnp::capability::Promise;
use capnp_rpc::pry;
use libp2p::PeerId;
use std::time::Duration;

/// Timeout for the caller's wait. The Cell still owns the native attempt.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);

pub struct StreamDialerImpl {
    stream_control: libp2p_stream::Control,
    guard: EpochGuard,
    outbound: Option<crate::outbound::OutboundRegistry>,
}

impl StreamDialerImpl {
    pub fn new(stream_control: libp2p_stream::Control, guard: EpochGuard) -> Self {
        Self {
            stream_control,
            guard,
            outbound: None,
        }
    }

    pub fn with_outbound_registry(mut self, registry: crate::outbound::OutboundRegistry) -> Self {
        self.outbound = Some(registry);
        self
    }
}

#[allow(refining_impl_trait)]
impl system_capnp::stream_dialer::Server for StreamDialerImpl {
    fn dial(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::stream_dialer::DialParams,
        mut results: system_capnp::stream_dialer::DialResults,
    ) -> Promise<(), capnp::Error> {
        pry!(self.guard.check());

        let origin = params.hook.invocation_origin();
        let params = pry!(params.get());
        let peer_bytes = pry!(params.get_peer()).to_vec();
        let protocol_str = pry!(pry!(params.get_protocol())
            .to_str()
            .map_err(|e| capnp::Error::failed(e.to_string())));

        let peer_id = pry!(PeerId::from_bytes(&peer_bytes)
            .map_err(|e| capnp::Error::failed(format!("invalid peer ID: {e}"))));

        let stream_protocol = pry!(super::stream_protocol(protocol_str));

        if origin.is_none() {
            return Promise::err(capnp::Error::failed("missing invocation origin".into()));
        }
        let registry = pry!(self.outbound.as_ref().ok_or_else(|| {
            capnp::Error::failed("outbound ownership registry unavailable".into())
        }));
        let dial = pry!(crate::vat_dial::connect_raw_libp2p_owned(
            registry,
            origin,
            self.stream_control.clone(),
            peer_id,
            stream_protocol.clone(),
        ));

        Promise::from_future(async move {
            let stream = tokio::time::timeout(DIAL_TIMEOUT, dial)
                .await
                .map_err(|_| {
                    capnp::Error::failed(format!(
                        "timeout dialing {peer_id} on {stream_protocol} after {DIAL_TIMEOUT:?}"
                    ))
                })??;
            results.get().set_stream(stream);
            Ok(())
        })
    }
}
