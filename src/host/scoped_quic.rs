//! An interface binding belongs to one outbound QUIC v1 connection attempt.
//! Neither its Multiaddr nor the peer ID can distinguish two overlapping LANs.
//!
//! The pinned libp2p-quic transport 0.14.0 cannot bind a dial socket to an
//! interface: `GenTransport::dial` creates an unspecified IPv4 or IPv6 socket
//! or reuses a listener endpoint. This adapter leaves the stock transport in
//! charge of listeners, ordinary dials and hole punching, and replaces only
//! its dial route while a scoped intent is installed.

use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    num::NonZeroU32,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use anyhow::{ensure, Result};
use futures::{future::BoxFuture, AsyncRead, AsyncWrite, FutureExt};
use libp2p::{
    core::{
        muxing::{StreamMuxer, StreamMuxerBox, StreamMuxerEvent},
        transport::{self, ListenerId, PortUse, TransportError, TransportEvent},
        Endpoint as Role,
    },
    identity::Keypair,
    multiaddr::Protocol,
    swarm::{dial_opts::DialOpts, ConnectionId},
    Multiaddr, PeerId, Transport,
};
use quinn::{crypto::rustls::QuicClientConfig, rustls::pki_types::CertificateDer, VarInt};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use socket2::SockRef;
use tokio_util::sync::CancellationToken;

use super::Net;

// Match libp2p-quic 0.14.0 Config::new defaults. Keep receive windows
// unchanged; #1269 tracks a separate Quinn descriptor-retention study.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_IDLE_TIMEOUT_MS: u32 = 10_000;
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_BIDI_STREAMS: u32 = 256;
const STREAM_RECEIVE_WINDOW: u32 = 10_000_000;
const CONNECTION_RECEIVE_WINDOW: u32 = 15_000_000;

/// Failure cause recorded by the scoped QUIC dial future before it returns.
/// Swarm wraps transport errors in transport-choice combinators, so this
/// classification travels with the attempt instead of the error value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScopedQuicFailure {
    Cancelled,
    TimedOut,
    Interface,
    Handshake,
}

pub(super) type FailureCell = Arc<Mutex<Option<ScopedQuicFailure>>>;

fn record(failure: &FailureCell, cause: ScopedQuicFailure) {
    *failure.lock().unwrap() = Some(cause);
}

struct Intent {
    index: NonZeroU32,
    source: Ipv4Addr,
    target: SocketAddrV4,
    expected: Multiaddr,
    stop: CancellationToken,
    timeout: Duration,
    failure: FailureCell,
}

// libp2p-core's transport options only carry role and port use. Swarm 0.48
// calls Transport::dial synchronously while holding exclusive access. Never
// leave an intent installed while polling the Swarm or awaiting a dial.
#[derive(Clone, Default)]
pub(super) struct Dispatch {
    slot: Arc<Mutex<Option<Intent>>>,
    #[cfg(test)]
    pub(super) upgraded: Arc<tokio::sync::Notify>,
}

impl Dispatch {
    #[cfg(test)]
    pub(super) fn slot_is_empty(&self) -> bool {
        self.slot.lock().unwrap().is_none()
    }
}

struct Reset(Dispatch);

impl Drop for Reset {
    fn drop(&mut self) {
        self.0.slot.lock().unwrap().take();
    }
}

impl Net {
    /// Start one direct IPv4 QUIC v1 attempt on a Host-selected interface. The
    /// caller must cancel the generation on link or address replacement,
    /// including before reusing an interface index. A child token cancels just
    /// one dial. Cancellation applies until admission, never to an established
    /// session.
    pub fn dial_scoped_quic(
        &mut self,
        peer: PeerId,
        target: SocketAddrV4,
        index: NonZeroU32,
        source: Ipv4Addr,
        generation: &CancellationToken,
    ) -> Result<ConnectionId> {
        self.dial_scoped_quic_within(peer, target, index, source, generation, HANDSHAKE_TIMEOUT)
    }

    /// Same attempt with an explicit handshake timeout. Discovery selection
    /// uses a shorter probation before it starts the TCP fallback.
    pub(super) fn dial_scoped_quic_within(
        &mut self,
        peer: PeerId,
        target: SocketAddrV4,
        index: NonZeroU32,
        source: Ipv4Addr,
        generation: &CancellationToken,
        timeout: Duration,
    ) -> Result<ConnectionId> {
        Ok(self
            .dial_scoped_quic_observed(peer, target, index, source, generation, timeout)?
            .0)
    }

    pub(super) fn dial_scoped_quic_observed(
        &mut self,
        peer: PeerId,
        target: SocketAddrV4,
        index: NonZeroU32,
        source: Ipv4Addr,
        generation: &CancellationToken,
        timeout: Duration,
    ) -> Result<(ConnectionId, FailureCell)> {
        ensure!(!generation.is_cancelled(), "interface generation retired");
        ensure!(
            !source.is_unspecified() && !source.is_multicast() && !source.is_broadcast(),
            "invalid QUIC source"
        );
        ensure!(
            target.port() != 0
                && !target.ip().is_unspecified()
                && !target.ip().is_multicast()
                && !target.ip().is_broadcast(),
            "invalid QUIC destination"
        );
        let address = Multiaddr::from(*target.ip())
            .with(Protocol::Udp(target.port()))
            .with(Protocol::QuicV1);
        let opts = DialOpts::peer_id(peer)
            .addresses(vec![address.clone()])
            .allocate_new_port()
            .build();
        let id = opts.connection_id();
        let failure: FailureCell = Arc::new(Mutex::new(None));
        let intent = Intent {
            index,
            source,
            target,
            expected: address.with(Protocol::P2p(peer)),
            stop: generation.clone(),
            timeout,
            failure: failure.clone(),
        };
        let stream = &mut self.swarm.behaviour_mut().stream;
        stream.begin_scoped(id, peer, generation.clone())?;
        let dispatch = stream.quic_dispatch.clone();
        let _reset = Reset(dispatch.clone());
        assert!(dispatch.slot.lock().unwrap().replace(intent).is_none());
        // Synchronous rejection also reports FromSwarm::DialFailure.
        self.swarm.dial(opts)?;
        assert!(
            dispatch.slot.lock().unwrap().is_none(),
            "scoped QUIC dial was not dispatched synchronously"
        );
        Ok((id, failure))
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "scoped QUIC dial cancelled")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn interface_exists(index: NonZeroU32) -> bool {
    let mut name = [0 as libc::c_char; libc::IF_NAMESIZE];
    // SAFETY: if_indextoname writes at most IF_NAMESIZE bytes to this
    // caller-owned IF_NAMESIZE buffer and returns null if the index is absent.
    let ptr = unsafe { libc::if_indextoname(index.get(), name.as_mut_ptr()) };
    !ptr.is_null()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn bind(intent: &Intent) -> io::Result<UdpSocket> {
    if intent.stop.is_cancelled() {
        return Err(cancelled());
    }
    if !interface_exists(intent.index) {
        return Err(io::Error::other("QUIC interface no longer available"));
    }
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    let sock = SockRef::from(&socket);
    sock.bind_device_by_index_v4(Some(intent.index))?;
    socket.bind(&SocketAddrV4::new(intent.source, 0).into())?;
    if intent.stop.is_cancelled() {
        return Err(cancelled());
    }
    if sock.device_index_v4()? != Some(intent.index) {
        return Err(io::Error::other("QUIC interface no longer available"));
    }
    Ok(socket.into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn bind(_: &Intent) -> io::Result<UdpSocket> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "interface-bound QUIC unavailable",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_socket(probe: &UdpSocket, intent: &Intent) -> io::Result<()> {
    if !interface_exists(intent.index) {
        return Err(io::Error::other("QUIC interface no longer available"));
    }
    let local = probe.local_addr()?;
    let device = SockRef::from(probe).device_index_v4()?;
    if local.ip() != intent.source || device != Some(intent.index) {
        return Err(io::Error::other("QUIC interface changed during connect"));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_socket(_: &UdpSocket, _: &Intent) -> io::Result<()> {
    Ok(())
}

async fn connect(
    intent: Intent,
    client_config: quinn::ClientConfig,
    endpoint_config: quinn::EndpointConfig,
) -> io::Result<(PeerId, StreamMuxerBox)> {
    if intent.stop.is_cancelled() {
        record(&intent.failure, ScopedQuicFailure::Cancelled);
        return Err(cancelled());
    }
    let socket = match bind(&intent) {
        Ok(socket) => socket,
        Err(error) => {
            let cause = if intent.stop.is_cancelled() {
                ScopedQuicFailure::Cancelled
            } else {
                ScopedQuicFailure::Interface
            };
            record(&intent.failure, cause);
            return Err(error);
        }
    };
    let probe = match socket.try_clone() {
        Ok(probe) => probe,
        Err(error) => {
            record(&intent.failure, ScopedQuicFailure::Interface);
            return Err(error);
        }
    };
    let endpoint =
        match quinn::Endpoint::new(endpoint_config, None, socket, Arc::new(quinn::TokioRuntime)) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                record(&intent.failure, ScopedQuicFailure::Interface);
                return Err(io::Error::other(format!("QUIC endpoint: {error}")));
            }
        };
    let connecting = match endpoint.connect_with(client_config, intent.target.into(), "l") {
        Ok(connecting) => connecting,
        Err(error) => {
            record(&intent.failure, ScopedQuicFailure::Handshake);
            endpoint.close(0u32.into(), b"");
            return Err(io::Error::other(error));
        }
    };
    let result = tokio::select! {
        biased;
        _ = intent.stop.cancelled() => {
            record(&intent.failure, ScopedQuicFailure::Cancelled);
            Err(cancelled())
        }
        result = tokio::time::timeout(intent.timeout, connecting) => match result {
            Err(_) => {
                record(&intent.failure, ScopedQuicFailure::TimedOut);
                Err(io::Error::new(io::ErrorKind::TimedOut, "QUIC handshake timed out"))
            }
            Ok(Err(error)) => {
                record(&intent.failure, ScopedQuicFailure::Handshake);
                Err(io::Error::other(error))
            }
            Ok(Ok(connection)) => Ok(connection),
        },
    };
    let connection = match result {
        Ok(connection) => connection,
        Err(error) => {
            endpoint.close(0u32.into(), b"");
            return Err(error);
        }
    };
    if let Err(error) = verify_socket(&probe, &intent) {
        record(&intent.failure, ScopedQuicFailure::Interface);
        connection.close(0u32.into(), b"");
        endpoint.close(0u32.into(), b"");
        return Err(error);
    }
    let peer = match remote_peer_id(&connection) {
        Ok(peer) => peer,
        Err(error) => {
            record(&intent.failure, ScopedQuicFailure::Handshake);
            connection.close(0u32.into(), b"");
            endpoint.close(0u32.into(), b"");
            return Err(error);
        }
    };
    let muxer = ScopedConnection::new(connection, endpoint);
    Ok((peer, StreamMuxerBox::new(muxer)))
}

fn remote_peer_id(connection: &quinn::Connection) -> io::Result<PeerId> {
    let identity = connection
        .peer_identity()
        .ok_or_else(|| io::Error::other("no crypto identity in QUIC connection"))?;
    let certificates: Box<Vec<CertificateDer>> = identity
        .downcast()
        .map_err(|_| io::Error::other("unexpected QUIC peer identity"))?;
    let end_entity = certificates
        .first()
        .ok_or_else(|| io::Error::other("missing QUIC certificate"))?;
    let certificate = libp2p_tls::certificate::parse(end_entity)
        .map_err(|_| io::Error::other("invalid libp2p QUIC certificate"))?;
    Ok(certificate.peer_id())
}

// The rest of this file mirrors libp2p-quic 0.14.0's Connection and Stream
// over the pinned quinn public API. The scoped endpoint stays owned by the
// muxer: its socket closes when the connection is dropped or closed.
struct ScopedConnection {
    connection: quinn::Connection,
    endpoint: quinn::Endpoint,
    incoming: Option<BoxFuture<'static, io::Result<(quinn::SendStream, quinn::RecvStream)>>>,
    outgoing: Option<BoxFuture<'static, io::Result<(quinn::SendStream, quinn::RecvStream)>>>,
    closing: Option<BoxFuture<'static, quinn::ConnectionError>>,
}

impl ScopedConnection {
    fn new(connection: quinn::Connection, endpoint: quinn::Endpoint) -> Self {
        Self {
            connection,
            endpoint,
            incoming: None,
            outgoing: None,
            closing: None,
        }
    }
}

impl StreamMuxer for ScopedConnection {
    type Substream = ScopedStream;
    type Error = io::Error;

    fn poll_inbound(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::Substream, Self::Error>> {
        let this = self.get_mut();
        let incoming = this.incoming.get_or_insert_with(|| {
            let connection = this.connection.clone();
            async move { connection.accept_bi().await.map_err(io::Error::other) }.boxed()
        });
        let (send, recv) = futures::ready!(incoming.poll_unpin(cx))?;
        this.incoming.take();
        Poll::Ready(Ok(ScopedStream::new(send, recv)))
    }

    fn poll_outbound(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::Substream, Self::Error>> {
        let this = self.get_mut();
        let outgoing = this.outgoing.get_or_insert_with(|| {
            let connection = this.connection.clone();
            async move { connection.open_bi().await.map_err(io::Error::other) }.boxed()
        });
        let (send, recv) = futures::ready!(outgoing.poll_unpin(cx))?;
        this.outgoing.take();
        Poll::Ready(Ok(ScopedStream::new(send, recv)))
    }

    fn poll(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Result<StreamMuxerEvent, Self::Error>> {
        // QUIC migration is disabled, and the local socket is interface-bound.
        Poll::Pending
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        let closing = this.closing.get_or_insert_with(|| {
            this.connection.close(0u32.into(), &[]);
            let connection = this.connection.clone();
            async move { connection.closed().await }.boxed()
        });
        match futures::ready!(closing.poll_unpin(cx)) {
            quinn::ConnectionError::LocallyClosed => Poll::Ready(Ok(())),
            error => Poll::Ready(Err(io::Error::other(error))),
        }
    }
}

impl Drop for ScopedConnection {
    fn drop(&mut self) {
        self.endpoint.close(0u32.into(), b"");
    }
}

struct ScopedStream {
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    close_result: Option<Result<(), io::ErrorKind>>,
}

impl ScopedStream {
    fn new(send: quinn::SendStream, recv: quinn::RecvStream) -> Self {
        Self {
            send,
            recv,
            close_result: None,
        }
    }
}

impl AsyncRead for ScopedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if self.close_result.is_some_and(|result| result.is_err()) {
            return Poll::Ready(Ok(0));
        }
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for ScopedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.send)
            .poll_write(cx, buf)
            .map_err(Into::into)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(close_result) = self.close_result {
            return Poll::Ready(close_result.map_err(Into::into));
        }
        let close_result = futures::ready!(Pin::new(&mut self.send).poll_close(cx));
        self.close_result = Some(close_result.as_ref().map_err(|error| error.kind()).copied());
        Poll::Ready(close_result)
    }
}

type Upgraded = (PeerId, StreamMuxerBox);

fn quic_error(error: libp2p::quic::Error) -> io::Error {
    io::Error::other(error)
}

pub(super) fn transport(
    dispatch: Dispatch,
    keypair: &Keypair,
) -> std::result::Result<
    impl Transport<Output = Upgraded, Error = io::Error, Dial: Send, ListenerUpgrade: Send>
        + Send
        + Unpin,
    Box<dyn std::error::Error + Send + Sync>,
> {
    let client_config = client_config(keypair)?;
    let endpoint_config = endpoint_config(keypair);
    let inner = libp2p::quic::tokio::Transport::new(libp2p::quic::Config::new(keypair))
        .map(|(peer, connection), _| (peer, StreamMuxerBox::new(connection)))
        .map_err(quic_error);
    Ok(Adapter {
        inner,
        dispatch,
        client_config,
        endpoint_config,
    })
}

fn client_config(
    keypair: &Keypair,
) -> std::result::Result<quinn::ClientConfig, Box<dyn std::error::Error + Send + Sync>> {
    let tls = libp2p_tls::make_client_config(keypair, None)?;
    let crypto = QuicClientConfig::try_from(tls)?;
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_uni_streams(0u32.into());
    transport.max_concurrent_bidi_streams(MAX_CONCURRENT_BIDI_STREAMS.into());
    transport.datagram_receive_buffer_size(None);
    transport.keep_alive_interval(Some(KEEP_ALIVE_INTERVAL));
    transport.max_idle_timeout(Some(VarInt::from_u32(MAX_IDLE_TIMEOUT_MS).into()));
    transport.allow_spin(false);
    transport.stream_receive_window(STREAM_RECEIVE_WINDOW.into());
    transport.receive_window(CONNECTION_RECEIVE_WINDOW.into());
    transport.mtu_discovery_config(Some(Default::default()));
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

fn endpoint_config(keypair: &Keypair) -> quinn::EndpointConfig {
    let mut config = keypair
        .derive_secret(b"libp2p quic stateless reset key")
        .map(|secret| {
            let reset_key = Arc::new(ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret));
            quinn::EndpointConfig::new(reset_key)
        })
        .unwrap_or_default();
    config.supported_versions(vec![1]);
    config
}

struct Adapter<T> {
    inner: T,
    dispatch: Dispatch,
    client_config: quinn::ClientConfig,
    endpoint_config: quinn::EndpointConfig,
}

impl<T> Transport for Adapter<T>
where
    T: Transport<Output = Upgraded, Error = io::Error> + Unpin,
    T::Dial: Send + 'static,
    T::ListenerUpgrade: Send + 'static,
{
    type Output = T::Output;
    type Error = io::Error;
    type Dial = BoxFuture<'static, io::Result<Self::Output>>;
    type ListenerUpgrade = T::ListenerUpgrade;

    fn listen_on(
        &mut self,
        id: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<io::Error>> {
        self.inner.listen_on(id, addr)
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        self.inner.remove_listener(id)
    }

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
        Pin::new(&mut self.inner).poll(cx)
    }

    fn dial(
        &mut self,
        addr: Multiaddr,
        opts: transport::DialOpts,
    ) -> Result<Self::Dial, TransportError<io::Error>> {
        if let Some(intent) = self.dispatch.slot.lock().unwrap().take() {
            if intent.expected != addr || opts.role != Role::Dialer || opts.port_use != PortUse::New
            {
                return Err(TransportError::Other(io::Error::other(
                    "unexpected scoped QUIC route",
                )));
            }
            let client_config = self.client_config.clone();
            let endpoint_config = self.endpoint_config.clone();
            #[cfg(test)]
            let upgraded = self.dispatch.upgraded.clone();
            return Ok(Box::pin(async move {
                let result = connect(intent, client_config, endpoint_config).await?;
                #[cfg(test)]
                upgraded.notify_one();
                Ok(result)
            }));
        }
        let future = self.inner.dial(addr, opts)?;
        Ok(Box::pin(future))
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
