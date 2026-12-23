//! Lease the terminal only while the native shell owns command entry.
use crate::glia_cmd::descriptor::Mode;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::sync::LazyLock;
use tokio::io::{unix::AsyncFd, Interest};

const ENABLE_PASTE: &[u8] = b"\x1b[?2004h";
const DISABLE_PASTE: &[u8] = b"\x1b[?2004l";

pub(super) struct Terminal<'a> {
    input: AsyncFd<File>,
    output: AsyncFd<File>,
    input_mode: Mode<'a>,
    output_mode: Mode<'a>,
    saved: Option<libc::termios>,
}

impl Terminal<'static> {
    pub(super) fn open() -> io::Result<Self> {
        static INPUT: LazyLock<io::Stdin> = LazyLock::new(io::stdin);
        static OUTPUT: LazyLock<io::Stdout> = LazyLock::new(io::stdout);
        Self::acquire(INPUT.as_fd(), OUTPUT.as_fd())
    }
}

fn duplicate_tty(fd: BorrowedFd<'_>) -> io::Result<File> {
    let file = File::from(fd.try_clone_to_owned()?);
    if !file.is_terminal() {
        return Err(io::Error::other(
            "ww glia shell requires a terminal on stdin and stdout",
        ));
    }
    // SAFETY: the File owns the open descriptor throughout both calls.
    // An isolated PTY need not be the process's controlling terminal.
    let foreground = unsafe { libc::tcgetpgrp(file.as_raw_fd()) };
    if foreground > 0 && foreground != unsafe { libc::getpgrp() } {
        return Err(io::Error::other(
            "ww glia shell needs the foreground terminal",
        ));
    }
    Ok(file)
}

fn register(file: File, interest: Interest) -> io::Result<AsyncFd<File>> {
    // SAFETY: AsyncFd exclusively owns this File. Its descriptor is stable
    // until deregistration, including after a cancelled read or write.
    Ok(unsafe { AsyncFd::register_with_interest(file, interest) }?)
}

fn attributes(file: &File) -> io::Result<libc::termios> {
    let mut attrs = std::mem::MaybeUninit::uninit();
    // SAFETY: tcgetattr initializes the supplied termios on success.
    unsafe {
        if libc::tcgetattr(file.as_raw_fd(), attrs.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(attrs.assume_init())
    }
}

fn set(file: &File, attrs: &libc::termios) -> io::Result<()> {
    loop {
        // SAFETY: both the descriptor and attributes are live. TCSANOW
        // avoids waiting for terminal output to drain during teardown.
        if unsafe { libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, attrs) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

impl<'a> Terminal<'a> {
    fn acquire(stdin: BorrowedFd<'a>, stdout: BorrowedFd<'a>) -> io::Result<Self> {
        let input = duplicate_tty(stdin)?;
        let output = duplicate_tty(stdout)?;
        let input_mode = Mode::nonblocking(stdin)?;
        let output_mode = Mode::nonblocking(stdout)?;
        let input = register(input, Interest::READABLE)?;
        let output = register(output, Interest::WRITABLE)?;
        let saved = attributes(input.get_ref())?;
        let mut raw = saved;
        // SAFETY: raw is a private copy of the initialized attributes.
        unsafe { libc::cfmakeraw(&mut raw) };
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        let terminal = Self {
            input,
            output,
            input_mode,
            output_mode,
            saved: Some(saved),
        };
        set(terminal.input.get_ref(), &raw)?;
        terminal.output.get_ref().write_all(ENABLE_PASTE)?;
        Ok(terminal)
    }

    pub(super) fn columns(&self) -> usize {
        let fd = self.output.get_ref().as_raw_fd();
        let mut size = std::mem::MaybeUninit::<libc::winsize>::uninit();
        // SAFETY: fd is live. TIOCGWINSZ fills the supplied winsize on success.
        let width = unsafe {
            if libc::ioctl(fd, libc::TIOCGWINSZ, size.as_mut_ptr()) != 0 {
                return 80;
            }
            size.assume_init().ws_col
        };
        match width {
            0 => 80,
            n => usize::from(n).clamp(8, 4096),
        }
    }

    pub(super) async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self
                .input
                .async_io(Interest::READABLE, |mut file| file.read(buf))
                .await
            {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }

    pub(super) async fn write(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            match self
                .output
                .async_io(Interest::WRITABLE, |mut file| file.write(bytes))
                .await
            {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub(super) fn restore(&mut self) -> io::Result<()> {
        let Some(saved) = self.saved.take() else {
            return Ok(());
        };
        // Keep output nonblocking until the final escape. Even a failed
        // write must leave termios and both file descriptions restored.
        let paste = self.output.get_ref().write_all(DISABLE_PASTE);
        set(self.input.get_ref(), &saved)
            .and(self.output_mode.restore())
            .and(self.input_mode.restore())
            .and(paste)
    }
}

impl Drop for Terminal<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
#[path = "../../../../tests/support/terminal.rs"]
mod terminal;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glia_cmd::descriptor::flags;
    use std::time::Duration;
    use tokio::time::timeout;

    #[test]
    fn refuses_redirected_output_before_changing_input() {
        let (_master, slave) = terminal::open_pty();
        let (reader, writer) = io::pipe().unwrap();
        let before = flags(&slave).unwrap();
        let saved = attributes(&slave).unwrap();
        assert!(Terminal::acquire(slave.as_fd(), writer.as_fd()).is_err());
        assert_eq!(flags(&slave).unwrap(), before);
        assert_eq!(attributes(&slave).unwrap().c_lflag, saved.c_lflag);
        drop(writer);
        assert!(terminal::read_output(reader).is_empty());
    }

    #[tokio::test]
    async fn raw_keys_and_restoration_after_close_or_dropped_read() {
        for explicit in [false, true] {
            let (mut master, slave) = terminal::open_pty();
            let saved = attributes(&slave).unwrap();
            let blocking = flags(&slave).unwrap() & libc::O_NONBLOCK;
            {
                let mut tty = Terminal::acquire(slave.as_fd(), slave.as_fd()).unwrap();
                master.write_all(b"\x03").unwrap();
                let mut key = [0];
                let n = timeout(Duration::from_secs(2), tty.read(&mut key))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(n, 1);
                assert_eq!(key[0], 3);
                assert!((8..=4096).contains(&tty.columns()));
                timeout(Duration::from_secs(2), tty.write(b"# "))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(futures::poll!(std::pin::pin!(tty.read(&mut key))).is_pending());
                if explicit {
                    tty.restore().unwrap();
                }
            }
            assert_eq!(flags(&slave).unwrap() & libc::O_NONBLOCK, blocking);
            // A non-consuming poll clears Darwin's transient PENDIN flag.
            let mut fd = libc::pollfd {
                fd: slave.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd describes one live pollfd for the zero timeout.
            assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
            let after = attributes(&slave).unwrap();
            assert_eq!(after.c_iflag, saved.c_iflag);
            assert_eq!(after.c_oflag, saved.c_oflag);
            assert_eq!(after.c_lflag, saved.c_lflag);
            assert_eq!(after.c_cflag, saved.c_cflag);
            assert_eq!(after.c_cc, saved.c_cc);
            let expected = [ENABLE_PASTE, b"# ", DISABLE_PASTE].concat();
            let mut bytes = vec![0; expected.len()];
            {
                let _mode = Mode::nonblocking(master.as_fd()).unwrap();
                (&master).read_exact(&mut bytes).unwrap();
            }
            assert_eq!(bytes, expected);
            drop(slave);
            assert!(terminal::read_output(master).is_empty());
        }
    }
}
