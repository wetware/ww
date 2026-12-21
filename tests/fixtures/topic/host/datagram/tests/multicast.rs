//! Opt-in socket tests. No network access in the default fixture suite.
use super::*;
use nix::{
    libc,
    net::if_::if_nametoindex,
    sys::socket::{recvmsg, setsockopt, sockopt, ControlMessageOwned, MsgFlags, SockaddrIn},
};
use socket2::{Domain, Socket, Type};
use std::{
    io::{self, IoSliceMut},
    num::NonZeroU32,
    os::fd::AsRawFd,
};
use tokio::{io::Interest, net::UdpSocket, task::JoinHandle};

#[cfg(target_os = "linux")]
mod linux;

fn bound(interface: &Interface) -> io::Result<Socket> {
    let index = NonZeroU32::new(interface.index).expect("interface index");
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    socket.bind_device_by_index_v4(Some(index))?;
    assert_eq!(socket.device_index_v4()?, Some(index));
    socket.set_nonblocking(true)?;
    Ok(socket)
}

fn join(interface: &Interface, group: SocketAddrV4) -> io::Result<UdpSocket> {
    let socket = bound(interface)?;
    socket.set_reuse_address(true)?;
    #[cfg(target_os = "linux")]
    socket.set_multicast_all_v4(false)?;
    setsockopt(&socket, sockopt::Ipv4PacketInfo, &true)?;
    // Leave unicast listeners on this port alone.
    socket.bind(&group.into())?;
    socket.join_multicast_v4(group.ip(), &interface.local)?;
    UdpSocket::from_std(socket.into())
}

// Sending from the group-bound receiver fails on macOS. Bind the sender
// to the generation's unicast address and let the kernel choose its port.
fn sender(interface: &Interface) -> io::Result<std::net::UdpSocket> {
    let socket = bound(interface)?;
    socket.bind(&SocketAddrV4::new(interface.local, 0).into())?;
    socket.set_multicast_if_v4(&interface.local)?;
    socket.set_multicast_loop_v4(interface.local.is_loopback())?;
    socket.set_multicast_ttl_v4(1)?;
    assert_eq!(socket.multicast_ttl_v4()?, 1);
    Ok(socket.into())
}

// Receive at most one bounded datagram per readiness event. The bound
// port supplies the destination port. IP_PKTINFO supplies group and index.
fn receive<'a>(
    socket: &UdpSocket,
    interface: &'a Interface,
    data: &'a mut [u8],
) -> io::Result<Packet<'a>> {
    let mut ancillary = nix::cmsg_space!(libc::in_pktinfo);
    let mut iov = [IoSliceMut::new(data)];
    let msg = recvmsg::<SockaddrIn>(
        socket.as_raw_fd(),
        &mut iov,
        Some(&mut ancillary),
        MsgFlags::empty(),
    )?;
    let truncated = msg
        .flags
        .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC);
    let source = msg.address.map(|a| SocketAddrV4::new(a.ip(), a.port()));
    let mut ingress = None;
    let mut destination = None;
    if !truncated {
        for cmsg in msg.cmsgs()? {
            if let ControlMessageOwned::Ipv4PacketInfo(info) = cmsg {
                #[cfg(target_os = "linux")]
                {
                    ingress = u32::try_from(info.ipi_ifindex).ok();
                }
                #[cfg(target_os = "macos")]
                {
                    ingress = Some(info.ipi_ifindex);
                }
                let group = Ipv4Addr::from(info.ipi_addr.s_addr.to_ne_bytes());
                destination = Some(SocketAddrV4::new(group, socket.local_addr()?.port()));
            }
        }
    }
    let len = msg.bytes;
    Ok(Packet {
        generation: interface,
        source,
        destination,
        ingress,
        truncated,
        data: &data[..len],
    })
}

struct Link {
    host: Host,
    source: SocketAddrV4,
    worker: JoinHandle<()>,
    stop: tokio::sync::oneshot::Sender<()>,
}

impl Link {
    fn open(
        name: &str,
        local: Ipv4Addr,
        group: SocketAddrV4,
        epoch: EpochGuard,
        recorder: Rc<Recorder>,
    ) -> capnp::Result<Self> {
        let index = if_nametoindex(name).unwrap();
        let interface = Interface { local, index };
        let socket = join(&interface, group).unwrap();
        let tx = sender(&interface).unwrap();
        let source = SocketAddrV4::new(local, tx.local_addr().unwrap().port());
        let mut epochs = epoch.receiver.clone();
        let issued = epoch.issued_seq;
        let host = Host::configured(epoch, recorder, interface, group)?;
        let (stop, closed) = tokio::sync::oneshot::channel();
        let owner = host.scope.clone();
        let worker = tokio::task::spawn_local(async move {
            tokio::select! {
                biased;
                _ = closed => {},
                Ok(_) = epochs.wait_for(|e| e.seq != issued) => {},
                result = pump(&owner, &socket, &tx) => result.expect("multicast I/O"),
            }
            // Closing both sockets drops membership and queued kernel data.
            drop((socket, tx));
            owner.egress.borrow_mut().clear();
            println!("CLOSED index={index} local={local}");
        });
        println!("JOIN index={index} source={source} group={group} ttl=1");
        Ok(Self {
            host,
            source,
            worker,
            stop,
        })
    }

    async fn retire(self) {
        // Signal the socket and cancel all Topic workers before yielding.
        let _ = self.stop.send(());
        self.host.retire().await;
        self.worker.await.unwrap();
    }

    async fn epoch_end(self) {
        // Keep the stop sender alive. Only the epoch change can wake the worker.
        self.worker.await.unwrap();
        assert!(self.host.scope.epoch.check().is_err());
        assert!(self.host.scope.egress.borrow().is_empty());
        self.host.retire().await;
    }
}

async fn pump(scope: &Scope, socket: &UdpSocket, tx: &std::net::UdpSocket) -> io::Result<()> {
    let mut data = [0; MAX_DATA];
    loop {
        tokio::select! {
            _ = scope.ready.notified() => {
                // Publication acknowledges the bounded outbox. Drain at most
                // FIFO frames in this poll, with no retry on a failed send.
                for (destination, bytes) in scope.egress.take() {
                    if scope.retired.get() || scope.epoch.check().is_err() { return Ok(()); }
                    assert_eq!(tx.send_to(&bytes, destination)?, bytes.len());
                }
            }
            result = socket.readable() => {
                result?;
                let packet = match socket.try_io(Interest::READABLE, || receive(socket, &scope.interface, &mut data)) {
                    Ok(packet) => packet,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(error) => return Err(error),
                };
                if scope.retired.get() || scope.epoch.check().is_err() { return Ok(()); }
                let (src, dst, index, truncated) = (packet.source, packet.destination, packet.ingress, packet.truncated);
                let admitted = scope.observe(packet).await.is_ok();
                println!("RX index={index:?} source={src:?} destination={dst:?} truncated={truncated} admitted={admitted}");
            }
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit IPv4 loopback multicast probe"]
async fn loopback() {
    check(async |executor| {
        let (epochs, receiver) = tokio::sync::watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let name = if cfg!(target_os = "macos") {
            "lo0"
        } else {
            "lo"
        };
        let link = Link::open(name, Ipv4Addr::LOCALHOST, GROUP, epoch, recorder())?;
        let listener = Listener::start(&executor, &link.host, None).await?;
        let source = link.source;
        listener.receive(b't', source).await;
        listener.release();
        publish(&listener.topic, &data(7)).await?;
        listener.receive(7, source).await;
        listener.release();
        epochs.send_modify(|e| e.seq += 1);
        link.epoch_end().await;
        listener.probe.command(Command::CheckFailed).await;
        listener.probe.exit().await?;
        let fresh = Link::open(
            name,
            Ipv4Addr::LOCALHOST,
            GROUP,
            EpochGuard::fixed(Epoch::zero()),
            recorder(),
        )?;
        fresh.retire().await;
        Ok(())
    })
    .await;
}
