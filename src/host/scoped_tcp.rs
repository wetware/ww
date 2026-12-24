//! An interface binding belongs to one outbound connection attempt. Neither
//! its Multiaddr nor the peer ID can distinguish two overlapping LANs.

use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
    num::NonZeroU32,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use anyhow::{ensure, Result};
use futures::future::BoxFuture;
use libp2p::{
    core::{
        muxing::StreamMuxerBox,
        transport::{self, Boxed, ListenerId, PortUse, TransportError, TransportEvent},
        upgrade::Version,
        Endpoint,
    },
    multiaddr::Protocol,
    noise,
    swarm::{dial_opts::DialOpts, ConnectionId},
    tcp, yamux, Multiaddr, PeerId, Transport,
};
use tokio_util::sync::CancellationToken;

use super::Net;

// Leave capacity under the Host's 16 pending outbound connections.
// Discovery peers count scoped TCP and QUIC attempts in one shared budget.
pub(super) const MAX_PENDING: usize = 4;

struct Intent {
    index: NonZeroU32,
    source: Ipv4Addr,
    target: SocketAddrV4,
    expected: Multiaddr,
    stop: CancellationToken,
}

// libp2p-core's transport options only carry role and port use. Swarm 0.48
// calls Transport::dial synchronously while holding exclusive access. Never
// leave an intent installed while polling the Swarm or awaiting a dial.
#[derive(Clone, Default)]
pub(super) struct Dispatch {
    slot: Arc<Mutex<Option<Intent>>>,
    #[cfg(test)]
    upgraded: Arc<tokio::sync::Notify>,
}

struct Reset(Dispatch);

impl Drop for Reset {
    fn drop(&mut self) {
        self.0.slot.lock().unwrap().take();
    }
}

impl Dispatch {
    #[cfg(test)]
    pub(super) fn slot_is_empty(&self) -> bool {
        self.slot.lock().unwrap().is_none()
    }
}

impl Net {
    /// Start one direct IPv4 attempt on a Host-selected interface. The caller
    /// must cancel the generation on link or address replacement, including
    /// before reusing an interface index. A child token cancels just one dial.
    /// Cancellation applies until admission, never to an established session.
    pub fn dial_scoped_tcp(
        &mut self,
        peer: PeerId,
        target: SocketAddrV4,
        index: NonZeroU32,
        source: Ipv4Addr,
        generation: &CancellationToken,
    ) -> Result<ConnectionId> {
        ensure!(!generation.is_cancelled(), "interface generation retired");
        ensure!(
            !source.is_unspecified() && !source.is_multicast() && !source.is_broadcast(),
            "invalid TCP source"
        );
        ensure!(
            target.port() != 0
                && !target.ip().is_unspecified()
                && !target.ip().is_multicast()
                && !target.ip().is_broadcast(),
            "invalid TCP destination"
        );
        let address = Multiaddr::from(*target.ip()).with(Protocol::Tcp(target.port()));
        let opts = DialOpts::peer_id(peer)
            .addresses(vec![address.clone()])
            .allocate_new_port()
            .build();
        let id = opts.connection_id();
        let intent = Intent {
            index,
            source,
            target,
            expected: address.with(Protocol::P2p(peer)),
            stop: generation.clone(),
        };
        let stream = &mut self.swarm.behaviour_mut().stream;
        stream.begin_scoped(id, peer, generation.clone())?;
        let dispatch = stream.dispatch.clone();
        let _reset = Reset(dispatch.clone());
        assert!(dispatch.slot.lock().unwrap().replace(intent).is_none());
        // Synchronous rejection also reports FromSwarm::DialFailure.
        self.swarm.dial(opts)?;
        assert!(
            dispatch.slot.lock().unwrap().is_none(),
            "scoped TCP dial was not dispatched synchronously"
        );
        Ok(id)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn connect(intent: Intent) -> io::Result<tcp::tokio::TcpStream> {
    use socket2::SockRef;
    let socket = tokio::net::TcpSocket::new_v4()?;
    let device = Some(intent.index);
    SockRef::from(&socket).bind_device_by_index_v4(device)?;
    socket.bind((intent.source, 0).into())?;
    if SockRef::from(&socket).device_index_v4()? != device || intent.stop.is_cancelled() {
        return Err(io::Error::other("TCP interface no longer available"));
    }
    let stream = socket.connect(intent.target.into()).await?;
    if stream.local_addr()?.ip() != intent.source
        || SockRef::from(&stream).device_index_v4()? != device
    {
        return Err(io::Error::other("TCP interface changed during connect"));
    }
    stream.set_nodelay(true)?;
    Ok(tcp::tokio::TcpStream(stream))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn connect(_: Intent) -> io::Result<tcp::tokio::TcpStream> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "interface-bound TCP unavailable",
    ))
}

type Upgraded = (PeerId, StreamMuxerBox);

pub(super) fn transport(
    dispatch: Dispatch,
    noise: noise::Config,
) -> impl Transport<Output = Upgraded, Error = io::Error, Dial: Send, ListenerUpgrade: Send> + Send + Unpin
{
    let tcp = Adapter {
        inner: tcp::tokio::Transport::default(),
        dispatch: dispatch.clone(),
        dial: dial_tcp,
    }
    .upgrade(Version::V1Lazy)
    .authenticate(noise)
    .multiplex(yamux::Config::default())
    .boxed();
    Adapter {
        inner: tcp,
        dispatch,
        dial: dial_upgraded,
    }
}

fn dial_tcp(
    inner: &mut tcp::tokio::Transport,
    dispatch: &Dispatch,
    addr: Multiaddr,
    opts: transport::DialOpts,
) -> Dial<tcp::tokio::TcpStream> {
    let Some(intent) = dispatch.slot.lock().unwrap().take() else {
        return inner.dial(addr, opts);
    };
    if intent.expected != addr || opts.role != Endpoint::Dialer || opts.port_use != PortUse::New {
        return Err(TransportError::Other(io::Error::other(
            "unexpected scoped TCP route",
        )));
    }
    Ok(Box::pin(connect(intent)))
}

fn dial_upgraded(
    inner: &mut Boxed<Upgraded>,
    dispatch: &Dispatch,
    addr: Multiaddr,
    opts: transport::DialOpts,
) -> Dial<Upgraded> {
    let stop = dispatch
        .slot
        .lock()
        .unwrap()
        .as_ref()
        .map(|i| i.stop.clone());
    let future = inner.dial(addr, opts)?;
    let Some(stop) = stop else { return Ok(future) };
    #[cfg(test)]
    let upgraded = dispatch.upgraded.clone();
    // TCP no longer owns the socket during Noise and Yamux. Drop the whole
    // upgrade on cancellation. Streams checks again at Swarm admission.
    Ok(Box::pin(async move {
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "scoped TCP dial cancelled")),
            result = future => {
                #[cfg(test)]
                if result.is_ok() {
                    upgraded.notify_one();
                }
                result
            },
        }
    }))
}

// The two hooks change only dial. In particular the stock transport owns
// listener registration, port reuse and simultaneous-open role overrides.
type Dial<O> = Result<BoxFuture<'static, io::Result<O>>, TransportError<io::Error>>;
type DialHook<T> =
    fn(&mut T, &Dispatch, Multiaddr, transport::DialOpts) -> Dial<<T as Transport>::Output>;
struct Adapter<T: Transport> {
    inner: T,
    dispatch: Dispatch,
    dial: DialHook<T>,
}

impl<T: Transport<Error = io::Error> + Unpin> Transport for Adapter<T> {
    type Output = T::Output;
    type Error = io::Error;
    type Dial = BoxFuture<'static, io::Result<T::Output>>;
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
    fn dial(&mut self, addr: Multiaddr, opts: transport::DialOpts) -> Dial<T::Output> {
        (self.dial)(&mut self.inner, &self.dispatch, addr, opts)
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
