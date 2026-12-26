//! Keep unsolicited RTNETLINK notifications separate from the two dumps.
//! Only the kernel may supply interface records. No unbounded message channel.
use super::*;
use nix::sys::socket::{
    self, AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType,
};
use std::{collections::BTreeMap, io::IoSliceMut, os::fd::AsRawFd};

const BUFFER: usize = 65536;

fn open(groups: u32) -> io::Result<AsyncFd<OwnedFd>> {
    let fd = socket::socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkRoute,
    )?;
    socket::bind(fd.as_raw_fd(), &NetlinkAddr::new(0, groups))?;
    register(fd)
}

fn receive(fd: &OwnedFd, buf: &mut [u8]) -> io::Result<usize> {
    let mut io = [IoSliceMut::new(buf)];
    let msg =
        socket::recvmsg::<NetlinkAddr>(fd.as_raw_fd(), &mut io, None, MsgFlags::MSG_DONTWAIT)?;
    if msg
        .flags
        .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
        || msg.bytes == 0
        || msg.address.is_none_or(|a| a.pid() != 0)
    {
        return Err(invalid());
    }
    Ok(msg.bytes)
}

pub(super) struct Source {
    pub(super) fd: AsyncFd<OwnedFd>,
    buf: Box<[u8]>,
}

impl Source {
    pub(super) fn open() -> io::Result<Self> {
        Ok(Self {
            fd: open((libc::RTMGRP_LINK | libc::RTMGRP_IPV4_IFADDR) as u32)?,
            buf: vec![0; BUFFER].into_boxed_slice(),
        })
    }

    pub(super) fn read(&mut self, emit: &mut impl FnMut(Change)) -> io::Result<()> {
        let n = receive(self.fd.get_ref(), &mut self.buf)?;
        messages(&self.buf[..n], None, |event| {
            emit(match event {
                Record::Link(index, false) => Change::Link(index),
                Record::Link(_, true) => Change::Rescan,
                Record::Address(row) => Change::Address(row.interface.local),
            });
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn audit(&self, _: &mut impl FnMut(Change)) -> io::Result<()> {
        Ok(())
    }
    pub(super) fn commit(&mut self, _: Snapshot) {}
}

#[derive(Debug)]
pub(super) struct Snapshot {
    pub(super) rows: Vec<Assignment>,
}

pub(super) async fn snapshot(limit: usize) -> io::Result<Snapshot> {
    let fd = open(0)?;
    let mut buf = vec![0; BUFFER];
    let mut links = BTreeMap::new();
    let mut rows = Vec::new();
    for kind in [libc::RTM_GETLINK, libc::RTM_GETADDR] {
        let seq = u32::from(kind);
        // nlmsghdr followed by rtgenmsg padded to four bytes.
        let mut req = [0u8; 20];
        req[..4].copy_from_slice(&20u32.to_ne_bytes());
        req[4..6].copy_from_slice(&kind.to_ne_bytes());
        req[6..8].copy_from_slice(&((libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16).to_ne_bytes());
        req[8..12].copy_from_slice(&seq.to_ne_bytes());
        if kind == libc::RTM_GETADDR {
            req[16] = libc::AF_INET as u8;
        }
        socket::sendto(
            fd.as_raw_fd(),
            &req,
            &NetlinkAddr::new(0, 0),
            MsgFlags::empty(),
        )?;
        loop {
            let n = fd
                .async_io(tokio::io::Interest::READABLE, |fd| receive(fd, &mut buf))
                .await?;
            let done = messages(&buf[..n], Some(seq), |record| {
                match record {
                    Record::Link(index, eligible)
                        if kind == libc::RTM_GETLINK && links.len() < limit =>
                    {
                        if links.insert(index, eligible).is_some() {
                            return Err(invalid());
                        }
                    }
                    Record::Address(mut row) if kind == libc::RTM_GETADDR && rows.len() < limit => {
                        row.eligible &= *links.get(&row.interface.index).ok_or_else(invalid)?;
                        rows.push(row);
                    }
                    _ => return Err(invalid()),
                }
                Ok(())
            })?;
            if done {
                break;
            }
        }
    }
    Ok(Snapshot { rows })
}

enum Record {
    Link(NonZeroU32, bool),
    Address(Assignment),
}

fn u16_at(b: &[u8], i: usize) -> io::Result<u16> {
    Ok(u16::from_ne_bytes(
        b.get(i..i + 2).ok_or_else(invalid)?.try_into().unwrap(),
    ))
}
fn u32_at(b: &[u8], i: usize) -> io::Result<u32> {
    Ok(u32::from_ne_bytes(
        b.get(i..i + 4).ok_or_else(invalid)?.try_into().unwrap(),
    ))
}

// Linux UAPI nlmsghdr, ifinfomsg, ifaddrmsg and rtattr. All integers
// except IPv4 octets have native byte order. Unknown attributes are skipped.
fn messages(
    mut bytes: &[u8],
    seq: Option<u32>,
    mut record: impl FnMut(Record) -> io::Result<()>,
) -> io::Result<bool> {
    while !bytes.is_empty() {
        let n = u32_at(bytes, 0)? as usize;
        let kind = u16_at(bytes, 4)?;
        let flags = u16_at(bytes, 6)?;
        let body = bytes.get(16..n).ok_or_else(invalid)?;
        if seq.is_some() && flags & libc::NLM_F_DUMP_INTR as u16 != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let sequence = u32_at(bytes, 8)?;
        if seq.is_some_and(|s| sequence != s) {
            return Err(invalid());
        }
        bytes = bytes.get(n.next_multiple_of(4)..).ok_or_else(invalid)?;
        match kind {
            libc::RTM_NEWLINK | libc::RTM_DELLINK => {
                if body.len() < 16 || (seq.is_some() && kind != libc::RTM_NEWLINK) {
                    return Err(invalid());
                }
                let idx = NonZeroU32::new(u32_at(body, 4)?).ok_or_else(invalid)?;
                let flags = u32_at(body, 8)? as i32;
                let needed = libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_MULTICAST;
                let ok = kind == libc::RTM_NEWLINK
                    && flags & needed == needed
                    && flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) == 0;
                record(Record::Link(idx, ok))?;
            }
            libc::RTM_NEWADDR | libc::RTM_DELADDR if seq.is_none() || kind == libc::RTM_NEWADDR => {
                record(Record::Address(address(body)?))?
            }
            k if k == libc::NLMSG_DONE as u16
                && seq.is_some()
                && bytes.is_empty()
                && (body.is_empty() || u32_at(body, 0)? == 0) =>
            {
                return Ok(true)
            }
            _ => return Err(invalid()),
        }
    }
    Ok(false)
}

fn address(body: &[u8]) -> io::Result<Assignment> {
    let index = NonZeroU32::new(u32_at(body, 4)?).ok_or_else(invalid)?;
    if body[0] != libc::AF_INET as u8 || body[1] > 32 {
        return Err(invalid());
    }
    let mut flags = u32::from(body[2]);
    let mut local = None;
    let mut attrs = &body[8..];
    while !attrs.is_empty() {
        let n = usize::from(u16_at(attrs, 0)?);
        let value = attrs.get(4..n).ok_or_else(invalid)?;
        match u16_at(attrs, 2)? {
            libc::IFA_LOCAL => {
                local = Some(Ipv4Addr::from(
                    <[u8; 4]>::try_from(value).map_err(|_| invalid())?,
                ))
            }
            libc::IFA_FLAGS => flags = u32_at(value, 0)?,
            _ => {}
        }
        attrs = attrs.get(n.next_multiple_of(4)..).ok_or_else(invalid)?;
    }
    Ok(Assignment {
        interface: Interface {
            index,
            local: local.ok_or_else(invalid)?,
            prefix_len: body[1],
        },
        eligible: flags & (libc::IFA_F_TENTATIVE | libc::IFA_F_DADFAILED | libc::IFA_F_DEPRECATED)
            == 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{sync::mpsc, task::LocalSet};

    #[test]
    fn rejects_incomplete_malformed_and_interrupted_records() {
        let mut done = [0u8; 20];
        done[..4].copy_from_slice(&20u32.to_ne_bytes());
        done[4..6].copy_from_slice(&(libc::NLMSG_DONE as u16).to_ne_bytes());
        for len in 1..done.len() {
            assert!(messages(&done[..len], Some(0), |_| Ok(())).is_err());
        }
        assert!(messages(&done, Some(0), |_| Ok(())).unwrap());
        assert!(messages(&done, Some(1), |_| Ok(())).is_err());
        done[6..8].copy_from_slice(&(libc::NLM_F_DUMP_INTR as u16).to_ne_bytes());
        assert!(messages(&done, Some(0), |_| Ok(())).is_err());
        for n in [0u16, 3, 7, 9] {
            let mut addr = [0; 16];
            addr[0] = libc::AF_INET as u8;
            addr[4..8].copy_from_slice(&41u32.to_ne_bytes());
            addr[8..10].copy_from_slice(&n.to_ne_bytes());
            addr[10..12].copy_from_slice(&libc::IFA_LOCAL.to_ne_bytes());
            assert!(address(&addr).is_err());
        }
    }

    fn step(name: &str) {
        println!("STEP {name}");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), name);
    }

    fn fds() -> usize {
        std::fs::read_dir("/proc/self/fd").unwrap().count()
    }

    #[tokio::test]
    #[ignore = "requires tests/interface_observer_linux.py in a private network namespace"]
    async fn namespace() {
        assert!(std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .any(|l| l.starts_with("CapEff:") && l.ends_with("0000000000000000")));
        LocalSet::new()
            .run_until(async {
                let baseline = fds();
                let mut s = Source::open().unwrap();
                let mut m = super::super::tests::manager();
                let obs = m.subscribed();
                let scan = m.begin_scan(&obs).unwrap();
                let snap = snapshot(32).await.unwrap();
                step("startup");
                assert!(drain(&mut s, &mut m, &obs).await.unwrap());
                assert_eq!(
                    m.reconcile(scan, &snap.rows, |_| async {}),
                    Reconciled::Stale
                );

                // The final snapshot equals the initial one. ENOBUFS must
                // invalidate B too, even though only A received address events.
                let snap = snapshot(32).await.unwrap();
                let scan = m.begin_scan(&obs).unwrap();
                let mut owners = Vec::new();
                assert_eq!(
                    m.reconcile(scan, &snap.rows, |g| {
                        owners.push(g.clone());
                        async move {
                            g.cancelled().await;
                        }
                    }),
                    Reconciled::Current
                );
                assert_eq!(owners.len(), 2);
                socket::setsockopt(s.fd.get_ref(), socket::sockopt::RcvBuf, &1024).unwrap();
                step("overflow");
                assert!(drain(&mut s, &mut m, &obs).await.unwrap());
                assert!(owners.iter().all(|g| !g.is_live()));
                assert_eq!(snapshot(32).await.unwrap().rows, snap.rows);
                drop(s);
                m.shutdown().await.unwrap();
                assert_eq!(fds(), baseline);
                println!("PASS startup race and overflow retired both owners");

                let (tx, mut rx) = mpsc::channel(8);
                let stop = CancellationToken::new();
                let watch = tokio::task::spawn_local(super::super::tests::manager().watch(
                    stop.clone(),
                    move |g| {
                        let tx = tx.clone();
                        async move {
                            tx.try_send(g.clone()).unwrap();
                            g.cancelled().await;
                        }
                    },
                ));
                let mut a = rx.recv().await.unwrap();
                let mut b = rx.recv().await.unwrap();
                if a.interface().index > b.interface().index {
                    std::mem::swap(&mut a, &mut b);
                }
                assert_eq!(a.interface().index.get(), 41);
                assert_eq!(b.interface().index.get(), 42);
                for (action, ip) in [("identical", 1), ("replace", 3), ("reuse", 3)] {
                    step(action);
                    a.cancelled().await;
                    let fresh = rx.recv().await.unwrap();
                    assert!(!Arc::ptr_eq(&a, &fresh));
                    assert_eq!(fresh.interface().index.get(), 41);
                    assert_eq!(fresh.interface().local, Ipv4Addr::new(192, 0, 2, ip));
                    assert!(b.is_live());
                    a = fresh;
                    println!("PASS {action} with B unchanged");
                }
                step("duplicate");
                a.cancelled().await;
                assert!(b.is_live());
                // Use an independent owner as a barrier across the ambiguous snapshot.
                let c = rx.recv().await.unwrap();
                assert_eq!(c.interface().index.get(), 44);
                step("restore");
                let fresh = rx.recv().await.unwrap();
                assert_eq!(fresh.interface(), a.interface());
                assert!(b.is_live() && c.is_live());
                stop.cancel();
                watch.await.unwrap().unwrap();
                assert!(!fresh.is_live() && !b.is_live() && !c.is_live());
                assert_eq!(fds(), baseline);
                println!("PASS duplicate withheld, recovery, cancellation and descriptor cleanup");
            })
            .await;
    }
}
