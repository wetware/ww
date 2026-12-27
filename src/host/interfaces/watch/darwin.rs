//! Darwin assigns kernel event IDs before applying socket filters. Account
//! for every ID on one unfiltered socket, then discard unrelated events.
use super::*;
use nix::{
    ifaddrs::getifaddrs,
    net::if_::InterfaceFlags as Flags,
    sys::socket::{recvmsg, MsgFlags},
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::IoSliceMut,
    os::fd::AsRawFd,
};

// <sys/kern_event.h> _IOR('e',1,u_int32_t), _IOW('e',2,struct kev_request).
const GET_ID: libc::c_ulong = 0x4004_6501;
const SET_FILTER: libc::c_ulong = 0x800c_6502;

fn counter(fd: &OwnedFd) -> io::Result<u32> {
    let mut id = 0u32;
    // SAFETY: The kernel writes one u32 to this live, aligned output.
    if unsafe { libc::ioctl(fd.as_raw_fd(), GET_ID, &mut id) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

pub(super) struct Source {
    pub(super) fd: AsyncFd<OwnedFd>,
    names: BTreeMap<String, NonZeroU32>,
    sequence: Sequence,
    buf: Box<[u8]>,
}

// A counter sample can precede enqueue. Allow reordering within a bounded
// window. A gap does not by itself establish loss.
#[derive(Default)]
struct Sequence {
    through: u32,
    pending: BTreeSet<u32>,
    gap: Option<Instant>,
}

impl Sequence {
    fn accept(&mut self, id: u32, emit: &mut impl FnMut(Change)) -> bool {
        let delta = id.wrapping_sub(self.through);
        if delta == 0 || delta > i32::MAX as u32 {
            return false; // already covered by the initial baseline or a rescan
        }
        if delta == 1 {
            self.through = id;
            while self.pending.remove(&self.through.wrapping_add(1)) {
                self.through = self.through.wrapping_add(1);
            }
            self.gap = None;
        } else if self.pending.contains(&id) {
            return false;
        } else if self.pending.len() < 64 {
            self.pending.insert(id);
        } else {
            // Bounded reorder storage exhausted. The next complete scan
            // establishes a new baseline even if the kernel later catches up.
            *self = Self {
                through: id,
                ..Self::default()
            };
            emit(Change::Lost);
            return false;
        }
        true
    }

    fn audit(&mut self, current: u32, emit: &mut impl FnMut(Change)) {
        if self.through == current && self.pending.is_empty() {
            self.gap = None;
            return;
        }
        // Block new admissions from a suspect enumeration. Only retire if
        // the same hole persists across another drain after the retry delay.
        let since = self.gap.get_or_insert_with(Instant::now);
        if since.elapsed() < RETRY {
            emit(Change::Rescan);
        } else {
            *self = Self {
                through: current,
                ..Self::default()
            };
            emit(Change::Lost);
        }
    }
}

impl Source {
    pub(super) fn open() -> io::Result<Self> {
        let socket = Socket::new(
            Domain::from(libc::AF_SYSTEM),
            Type::RAW,
            Some(Protocol::from(libc::SYSPROTO_EVENT)),
        )?;
        socket.set_nonblocking(true)?;
        socket.set_recv_buffer_size(128 * 1024)?;
        let fd = OwnedFd::from(socket);
        let all = [0u32; 3];
        // SAFETY: kev_request is exactly three native u32 fields. The
        // kernel copies them synchronously. Zero selects every vendor.
        if unsafe { libc::ioctl(fd.as_raw_fd(), SET_FILTER, all.as_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let sequence = Sequence {
            through: counter(&fd)?,
            ..Sequence::default()
        };
        Ok(Self {
            fd: register(fd)?,
            names: BTreeMap::new(),
            sequence,
            buf: vec![0; 8192].into_boxed_slice(),
        })
    }

    pub(super) fn read(&mut self, emit: &mut impl FnMut(Change)) -> io::Result<()> {
        let mut io = [IoSliceMut::new(&mut self.buf)];
        let msg = recvmsg::<()>(self.fd.as_raw_fd(), &mut io, None, MsgFlags::MSG_DONTWAIT)?;
        if msg
            .flags
            .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
        {
            return Err(invalid());
        }
        let n = msg.bytes;
        event(&self.buf[..n], &mut self.sequence, &self.names, emit)
    }

    pub(super) fn audit(&mut self, emit: &mut impl FnMut(Change)) -> io::Result<()> {
        self.sequence.audit(counter(self.fd.get_ref())?, emit);
        Ok(())
    }

    pub(super) fn commit(&mut self, snapshot: Snapshot) {
        self.names = snapshot.names;
    }
}

// <sys/kern_event.h> kern_event_msg, <net/if_var.h> net_event_data,
// <net/net_kev.h> event codes and <netinet/in_var.h> kev_in_data.
fn event(
    bytes: &[u8],
    sequence: &mut Sequence,
    names: &BTreeMap<String, NonZeroU32>,
    emit: &mut impl FnMut(Change),
) -> io::Result<()> {
    let word = |i: usize| -> io::Result<u32> {
        Ok(u32::from_ne_bytes(
            bytes.get(i..i + 4).ok_or_else(invalid)?.try_into().unwrap(),
        ))
    };
    if bytes.len() < 24 || word(0)? as usize != bytes.len() {
        return Err(invalid());
    }
    if !sequence.accept(word(16)?, emit) || word(4)? != 1 || word(8)? != 1 {
        return Ok(());
    }
    let kind = word(12)?;
    let code = word(20)?;
    match (kind, code) {
        (1, 1..=6) | (2, 1 | 9..=13 | 16) => {}
        _ => return Ok(()), // includes our own multicast joins and leaves
    }
    let raw = bytes.get(32..48).ok_or_else(invalid)?;
    let stem =
        std::str::from_utf8(raw.split(|b| *b == 0).next().unwrap()).map_err(|_| invalid())?;
    let name = format!("{stem}{}", word(28)?);
    // if_nametoindex can already fail at detach. Consult the last
    // committed snapshot, never a later occupant of this name.
    let index = names.get(&name);
    if kind == 1 {
        let ip = Ipv4Addr::from(word(48)?.to_ne_bytes());
        emit(Change::Address(ip));
    }
    match (kind, code, index) {
        (2, 9..=13 | 16, Some(&idx)) | (1, 2 | 6, Some(&idx)) => emit(Change::Link(idx)),
        _ => emit(Change::Rescan),
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct Snapshot {
    pub(super) rows: Vec<Assignment>,
    names: BTreeMap<String, NonZeroU32>,
}

pub(super) async fn snapshot(limit: usize) -> io::Result<Snapshot> {
    // Resolve names and addresses from one getifaddrs result. Never look
    // up an index separately after the interface may have disappeared.
    let mut names = BTreeMap::new();
    let mut rows = Vec::new();
    let mut addresses = Vec::new();
    for row in getifaddrs()? {
        let Some(address) = row.address else { continue };
        if let Some(link) = address.as_link_addr() {
            let index = NonZeroU32::new(link.ifindex().try_into().map_err(|_| invalid())?)
                .ok_or_else(invalid)?;
            if names.len() >= limit || names.insert(row.interface_name, index).is_some() {
                return Err(invalid());
            }
        } else if let Some(ip) = address.as_sockaddr_in() {
            if addresses.len() >= limit {
                return Err(invalid());
            }
            let mask = u32::from(
                row.netmask
                    .as_ref()
                    .and_then(|n| n.as_sockaddr_in())
                    .ok_or_else(invalid)?
                    .ip(),
            );
            if mask.leading_ones() != mask.count_ones() {
                return Err(invalid());
            }
            let eligible = row
                .flags
                .contains(Flags::IFF_UP | Flags::IFF_RUNNING | Flags::IFF_MULTICAST)
                && !row
                    .flags
                    .intersects(Flags::IFF_LOOPBACK | Flags::IFF_POINTOPOINT);
            addresses.push((
                row.interface_name,
                ip.ip(),
                mask.leading_ones() as u8,
                eligible,
            ));
        }
    }
    for (name, local, prefix_len, eligible) in addresses {
        let index = *names.get(&name).ok_or_else(invalid)?;
        rows.push(Assignment {
            interface: Interface {
                index,
                local,
                prefix_len,
            },
            eligible,
        });
    }
    Ok(Snapshot { names, rows })
}

#[cfg(test)]
mod tests;
