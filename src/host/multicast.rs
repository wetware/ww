//! An explicitly provisioned IPv4 multicast membership on one LocalSet.
//! The caller retires the owner before replacing the link or address, even
//! when the OS reuses the same interface index. No automatic observation.

use authority::EpochGuard;
use nix::{
    libc,
    sys::socket::{recvmsg, setsockopt, sockopt, ControlMessageOwned, MsgFlags, SockaddrIn},
};
use rpc::{
    local_tasks,
    topic::datagram::{DatagramLimits, DatagramPort, DatagramTopic},
};
use socket2::{Domain, Socket, Type};
use std::{
    io::{self, IoSliceMut},
    net::{Ipv4Addr, SocketAddrV4},
    num::NonZeroU32,
    os::fd::AsRawFd,
};
use tokio::{io::Interest, net::UdpSocket, sync::watch, task::JoinHandle};

/// The Host selects one local address and its on-link prefix for this generation.
#[derive(Clone, Copy, Debug)]
pub struct Interface {
    pub index: NonZeroU32,
    pub local: Ipv4Addr,
    pub prefix_len: u8,
}

impl Interface {
    fn on_link(self, ip: Ipv4Addr) -> bool {
        if self.prefix_len > 32
            || ip.is_unspecified()
            || ip.is_broadcast()
            || ip.is_multicast()
            || ip.is_loopback() != self.local.is_loopback()
        {
            return false;
        }
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix_len))
            .unwrap_or(0);
        let host = u32::from(ip) & !mask;
        u32::from(ip) & mask == u32::from(self.local) & mask
            && (self.prefix_len >= 31 || (host != 0 && host != !mask))
    }

    fn accepts(
        self,
        source: SocketAddrV4,
        index: u32,
        destination: Ipv4Addr,
        group: SocketAddrV4,
    ) -> bool {
        index == self.index.get()
            && destination == *group.ip()
            && source.port() != 0
            && self.on_link(*source.ip())
            && (self.local.is_loopback() || *source.ip() != self.local)
    }

    fn bound(self) -> io::Result<Socket> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
        socket.bind_device_by_index_v4(Some(self.index))?;
        if socket.device_index_v4()? != Some(self.index) {
            return Err(io::Error::other("multicast interface binding failed"));
        }
        socket.set_nonblocking(true)?;
        Ok(socket)
    }

    fn join(self, group: SocketAddrV4) -> io::Result<UdpSocket> {
        let socket = self.bound()?;
        socket.set_reuse_address(true)?;
        #[cfg(target_os = "linux")]
        socket.set_multicast_all_v4(false)?;
        setsockopt(&socket, sockopt::Ipv4PacketInfo, &true)?;
        // Bind to the group, leaving same-port unicast listeners alone.
        socket.bind(&group.into())?;
        #[cfg(target_os = "linux")]
        socket.join_multicast_v4_n(
            group.ip(),
            &socket2::InterfaceIndexOrAddress::Index(self.index.get()),
        )?;
        #[cfg(target_os = "macos")]
        socket.join_multicast_v4(group.ip(), &self.local)?;
        UdpSocket::from_std(socket.into())
    }

    fn sender(self) -> io::Result<std::net::UdpSocket> {
        // macOS rejects sends from the group-bound receiver.
        let socket = self.bound()?;
        socket.bind(&SocketAddrV4::new(self.local, 0).into())?;
        socket.set_multicast_if_v4(&self.local)?;
        socket.set_multicast_loop_v4(self.local.is_loopback())?;
        socket.set_multicast_ttl_v4(1)?;
        Ok(socket.into())
    }
}

/// Cumulative counts for this generation. Readers never hold packet data.
#[derive(Clone, Copy, Default, Debug)]
pub struct ReceiveCounts {
    pub admitted: u64,
    pub truncated: u64,
}

/// Drop requests shutdown. Await shutdown before reusing a membership.
pub struct MulticastTopic {
    topic: DatagramTopic,
    source: SocketAddrV4,
    counts: watch::Receiver<ReceiveCounts>,
    worker: JoinHandle<io::Result<()>>,
}

impl MulticastTopic {
    /// Open on the executor LocalSet. No reference is published until both
    /// sockets are configured. A partial failure drops all open sockets.
    pub fn open(
        name: impl Into<String>,
        interface: Interface,
        group: SocketAddrV4,
        epoch: EpochGuard,
        limits: DatagramLimits,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            interface.on_link(interface.local),
            "invalid multicast source or prefix"
        );
        anyhow::ensure!(
            group.ip().is_multicast() && group.port() != 0,
            "invalid multicast destination"
        );
        epoch.check()?;
        let rx = interface.join(group)?;
        let tx = interface.sender()?;
        let source = SocketAddrV4::new(interface.local, tx.local_addr()?.port());
        let topic = DatagramTopic::new(name, group, epoch.clone(), limits)?;
        let port = topic.port();
        let stop = topic.cancellation_token();
        let mut epochs = epoch.receiver;
        let (updates, counts) = watch::channel(ReceiveCounts::default());
        // Retire on terminal errors or task cancellation, even before first poll.
        let retire = stop.clone().drop_guard();
        let worker = tokio::task::spawn_local(local_tasks::track(async move {
            let _retire = retire;
            let mut data = vec![0; limits.ingress.payload_bytes];
            tokio::select! {
                biased;
                _ = stop.cancelled() => Ok(()),
                Ok(_) = epochs.wait_for(|e| e.seq != epoch.issued_seq) => Ok(()),
                result = pump(interface, group, &rx, &tx, port, &mut data, updates) => result,
            }
        }));
        Ok(Self {
            topic,
            source,
            counts,
            worker,
        })
    }

    pub fn topic(&self) -> &DatagramTopic {
        &self.topic
    }

    /// Actual local sender address, including its ephemeral port.
    pub fn source(&self) -> SocketAddrV4 {
        self.source
    }

    /// Observe ingress without retaining the owner. Drop watch borrows
    /// before awaiting other work on the LocalSet.
    pub fn counts(&self) -> watch::Receiver<ReceiveCounts> {
        self.counts.clone()
    }

    /// Wait for epoch retirement, executor shutdown or a terminal I/O error.
    pub async fn wait(self) -> io::Result<()> {
        let result = self.worker.await;
        self.topic.shutdown().await;
        result?
    }

    /// Stop new admission before yielding, then join socket and delivery work.
    pub async fn shutdown(self) -> io::Result<()> {
        self.topic.cancellation_token().cancel();
        self.wait().await
    }
}

enum Received {
    Truncated,
    Rejected,
    Packet(SocketAddrV4, usize),
}

// The bound port supplies the destination port. Require IP_PKTINFO for
// the group address and ingress index on every single datagram.
fn receive(
    socket: &UdpSocket,
    interface: Interface,
    group: SocketAddrV4,
    data: &mut [u8],
) -> io::Result<Received> {
    let mut ancillary = nix::cmsg_space!(libc::in_pktinfo);
    let mut iov = [IoSliceMut::new(data)];
    let msg = recvmsg::<SockaddrIn>(
        socket.as_raw_fd(),
        &mut iov,
        Some(&mut ancillary),
        MsgFlags::empty(),
    )?;
    if msg
        .flags
        .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
    {
        return Ok(Received::Truncated);
    }
    let Some(addr) = msg.address else {
        return Ok(Received::Rejected);
    };
    let source = SocketAddrV4::new(addr.ip(), addr.port());
    for cmsg in msg.cmsgs()? {
        if let ControlMessageOwned::Ipv4PacketInfo(info) = cmsg {
            #[cfg(target_os = "linux")]
            let Ok(index) = u32::try_from(info.ipi_ifindex) else {
                return Ok(Received::Rejected);
            };
            #[cfg(target_os = "macos")]
            let index = info.ipi_ifindex;
            let destination = Ipv4Addr::from(info.ipi_addr.s_addr.to_ne_bytes());
            if interface.accepts(source, index, destination, group) {
                return Ok(Received::Packet(source, msg.bytes));
            }
        }
    }
    Ok(Received::Rejected)
}

async fn pump(
    interface: Interface,
    group: SocketAddrV4,
    rx: &UdpSocket,
    tx: &std::net::UdpSocket,
    port: DatagramPort,
    data: &mut [u8],
    updates: watch::Sender<ReceiveCounts>,
) -> io::Result<()> {
    loop {
        tokio::select! {
            outgoing = port.recv() => {
                let Ok((destination, bytes)) = outgoing else { return Ok(()) };
                if port.check().is_err() { return Ok(()); }
                // A full kernel send buffer drops this publication. No retries.
                match tx.send_to(&bytes, destination) {
                    Ok(n) if n == bytes.len() => {},
                    Ok(_) => return Err(io::Error::other("partial multicast send")),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {},
                    Err(e) => return Err(e),
                }
            }
            result = rx.readable() => {
                result?;
                match rx.try_io(Interest::READABLE, || receive(rx, interface, group, data)) {
                    Ok(Received::Packet(source, len)) => {
                        if port.observe(source, &data[..len]).await.is_ok() {
                            updates.send_modify(|c| c.admitted = c.admitted.saturating_add(1));
                        }
                    }
                    Ok(Received::Truncated) => updates.send_modify(|c| c.truncated = c.truncated.saturating_add(1)),
                    Ok(Received::Rejected) => {},
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {},
                    Err(e) => return Err(e),
                }
            }
        }
        tokio::task::yield_now().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingress_requires_the_selected_link_group_and_unicast_source() {
        let interface = Interface {
            index: NonZeroU32::new(7).unwrap(),
            local: Ipv4Addr::new(192, 0, 2, 1),
            prefix_len: 24,
        };
        let group: SocketAddrV4 = "239.1.2.3:44000".parse().unwrap();
        let source: SocketAddrV4 = "192.0.2.22:49001".parse().unwrap();
        assert!(interface.accepts(source, 7, *group.ip(), group));
        assert!(!interface.accepts(source, 8, *group.ip(), group));
        assert!(!interface.accepts(source, 7, interface.local, group));
        assert!(!interface.accepts(source, 7, Ipv4Addr::new(239, 1, 2, 4), group));
        for ip in [
            interface.local,
            Ipv4Addr::LOCALHOST,
            *group.ip(),
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(192, 0, 2, 0),
            Ipv4Addr::new(192, 0, 2, 255),
            Ipv4Addr::new(192, 0, 3, 22),
        ] {
            assert!(!interface.accepts(
                SocketAddrV4::new(ip, source.port()),
                7,
                *group.ip(),
                group
            ));
        }
        assert!(!interface.accepts(SocketAddrV4::new(*source.ip(), 0), 7, *group.ip(), group));
    }
}
