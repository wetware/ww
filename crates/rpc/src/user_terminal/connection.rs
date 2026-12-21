//! Mark the login connection closed when Cap'n Proto observes disconnect.
//! Waiting for the RPC task to exit is too late. Inbound calls can still
//! complete while the driver flushes the transport.

use capnp::capability::Promise;
use capnp_rpc::{
    rpc_twoparty_capnp::Side, Connection, IncomingMessage, OutgoingMessage, VatNetwork,
};
use futures::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

pub(super) struct LoginNetwork {
    inner: Box<dyn VatNetwork<Side>>,
    closed: CancellationToken,
}

impl LoginNetwork {
    pub(super) fn wrap(
        stream: impl AsyncRead + AsyncWrite + 'static,
        closed: CancellationToken,
    ) -> Box<dyn VatNetwork<Side>> {
        Box::new(Self {
            inner: crate::vat_listener::server_network(stream),
            closed,
        })
    }
}

impl VatNetwork<Side> for LoginNetwork {
    fn connect(&mut self, side: Side) -> Option<Box<dyn Connection<Side>>> {
        let inner = self.inner.connect(side)?;
        Some(Box::new(LoginConnection {
            inner,
            closed: self.closed.clone(),
        }))
    }

    fn accept(&mut self) -> Promise<Box<dyn Connection<Side>>, capnp::Error> {
        let connection = self.inner.accept();
        let closed = self.closed.clone();
        Promise::from_future(async move {
            Ok(Box::new(LoginConnection {
                inner: connection.await?,
                closed,
            }) as Box<dyn Connection<Side>>)
        })
    }

    fn drive_until_shutdown(&mut self) -> Promise<(), capnp::Error> {
        self.inner.drive_until_shutdown()
    }
}

struct LoginConnection {
    inner: Box<dyn Connection<Side>>,
    closed: CancellationToken,
}

impl Connection<Side> for LoginConnection {
    fn incoming_invocation_origin(&self) -> Option<capnp::private::capability::InvocationOrigin> {
        self.inner.incoming_invocation_origin()
    }
    fn get_peer_vat_id(&self) -> Side {
        self.inner.get_peer_vat_id()
    }
    fn new_outgoing_message(&mut self, words: u32) -> Box<dyn OutgoingMessage> {
        self.inner.new_outgoing_message(words)
    }
    fn receive_incoming_message(
        &mut self,
    ) -> Promise<Option<Box<dyn IncomingMessage>>, capnp::Error> {
        self.inner.receive_incoming_message()
    }
    fn new_stream(
        &mut self,
    ) -> (
        Box<dyn capnp_rpc::FlowController>,
        Promise<(), capnp::Error>,
    ) {
        self.inner.new_stream()
    }
    fn shutdown(&mut self, result: capnp::Result<()>) -> Promise<(), capnp::Error> {
        self.closed.cancel();
        self.inner.shutdown(result)
    }
}
