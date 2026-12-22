//! A duplicated descriptor shares file status flags with its original.
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};

pub(super) fn flags(fd: &impl AsFd) -> io::Result<libc::c_int> {
    // SAFETY: the descriptor is borrowed for this call. F_GETFL takes no argument.
    let flags = unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

pub(super) struct Mode<'a> {
    fd: BorrowedFd<'a>,
    restore_blocking: bool,
}

impl<'a> Mode<'a> {
    pub(super) fn capture(fd: BorrowedFd<'a>) -> io::Result<Self> {
        Ok(Self {
            fd,
            restore_blocking: flags(&fd)? & libc::O_NONBLOCK == 0,
        })
    }

    pub(super) fn nonblocking(fd: BorrowedFd<'a>) -> io::Result<Self> {
        let mode = Self::capture(fd)?;
        if mode.restore_blocking {
            mode.set(flags(&fd)? | libc::O_NONBLOCK)?;
        }
        Ok(mode)
    }

    fn set(&self, value: libc::c_int) -> io::Result<()> {
        // SAFETY: the borrow keeps the descriptor open. F_SETFL takes an int.
        if unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_SETFL, value) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn restore(&mut self) -> io::Result<()> {
        if self.restore_blocking {
            let blocking = flags(&self.fd)? & !libc::O_NONBLOCK;
            self.set(blocking)?;
            self.restore_blocking = false;
        }
        Ok(())
    }
}

impl Drop for Mode<'_> {
    fn drop(&mut self) {
        // Also cover a dropped I/O future.
        let _ = self.restore();
    }
}
