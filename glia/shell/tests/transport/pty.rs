//! Private PTYs only. The test owns raw mode and maps fixed key traces.
//! Real CLI decoding, rendering and signal handling belong to the native client.
use super::*;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

#[path = "../../../../tests/support/terminal.rs"]
mod terminal;

fn attributes(slave: &File) -> libc::termios {
    let mut attrs = std::mem::MaybeUninit::uninit();
    // SAFETY: the live slave is a TTY. Read the structure only on success.
    unsafe {
        assert_eq!(libc::tcgetattr(slave.as_raw_fd(), attrs.as_mut_ptr()), 0);
        attrs.assume_init()
    }
}

fn set(slave: &File, attrs: &libc::termios) {
    // SAFETY: both the descriptor and the caller's saved settings are live.
    assert_eq!(
        unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, attrs) },
        0
    );
}

struct Lease<'a> {
    slave: &'a File,
    saved: libc::termios,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        set(self.slave, &self.saved);
        self.slave.write_all(b"\x1b[?2004l").unwrap();
    }
}

fn with_pty<T>(run: impl FnOnce(&mut File, &File) -> T) -> T {
    let (mut master, slave) = terminal::open_pty();
    let saved = attributes(&slave);
    let result = {
        let _lease = Lease {
            slave: &slave,
            saved,
        };
        let mut raw = saved;
        // SAFETY: raw is a local copy of the initialized terminal attributes.
        unsafe { libc::cfmakeraw(&mut raw) };
        set(&slave, &raw);
        (&slave).write_all(b"\x1b[?2004h").unwrap();
        run(&mut master, &slave)
    };
    // A non-consuming poll clears Darwin's transient PENDIN after ICANON.
    let mut fds = libc::pollfd {
        fd: slave.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: exactly one live pollfd is passed for a zero-duration poll.
    assert_eq!(unsafe { libc::poll(&mut fds, 1, 0) }, 0);
    let after = attributes(&slave);
    assert_eq!(after.c_iflag, saved.c_iflag);
    assert_eq!(after.c_oflag, saved.c_oflag);
    assert_eq!(after.c_cflag, saved.c_cflag);
    assert_eq!(after.c_lflag, saved.c_lflag);
    assert_eq!(after.c_cc, saved.c_cc);
    // Darwin can discard unread output on the final slave close.
    let modes = b"\x1b[?2004h\x1b[?2004l";
    assert_eq!(read(&master, modes.len()), modes);
    drop(slave);
    assert!(terminal::read_output(master).is_empty());
    result
}

fn read(mut slave: &File, n: usize) -> Vec<u8> {
    let mut keys = vec![0; n];
    slave.read_exact(&mut keys).unwrap();
    keys
}

#[test]
fn bracketed_paste_and_program_bytes_use_distinct_inputs() {
    with_pty(|master, slave| {
        let mut p = Pair::reliable();
        let data = b"\x1b[200~double\nx\x1b[201~";
        let mut captured = vec![];
        for byte in data {
            master.write_all(&[*byte]).unwrap();
            captured.extend(read(slave, 1));
        }
        let text = captured
            .strip_prefix(b"\x1b[200~")
            .unwrap()
            .strip_suffix(b"\x1b[201~")
            .unwrap();
        p.action(Action::Paste {
            range: 0..0,
            text: std::str::from_utf8(text).unwrap(),
        });
        master.write_all(b"\r\x1bs").unwrap();
        assert_eq!(read(slave, 1), b"\r");
        assert_eq!(
            p.action(Action::Enter(text.len())),
            Event::Draft(Change::InsertNewline)
        );
        assert_eq!(read(slave, 2), b"\x1bs");
        p.client.request(Action::Submit).unwrap();
        let s = p.send().unwrap();
        assert_eq!(s.source(), "double\nx\n");
        assert_eq!(p.recv(), [Event::Pending(1)]);
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        master.write_all(b"next\r").unwrap();
        writer.write_all(b"Z").unwrap();
        drop(writer);
        let mut program = vec![];
        reader.read_to_end(&mut program).unwrap();
        assert_eq!(program, b"Z");
        p.cell.finish(s, Outcome::Consumed).unwrap();
        assert_eq!(p.recv(), [Event::Finished(1, Outcome::Consumed)]);
        assert_eq!(read(slave, 5), b"next\r");
        master.write_all(b"\x04").unwrap();
        assert_eq!(read(slave, 1), b"\x04");
        assert_eq!(p.action(Action::Eof(0)), Event::Closed);
    });
}

fn blocked() -> (UnixStream, UnixStream) {
    let (mut tx, rx) = UnixStream::pair().unwrap();
    tx.set_nonblocking(true).unwrap();
    for _ in 0..1024 {
        match tx.write(&[0; FRAME_BYTES]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return (tx, rx),
            Ok(n) if n > 0 => (),
            other => panic!("unexpected write {other:?}"),
        }
    }
    panic!("failed to reach backpressure");
}

#[test]
fn native_interrupt_deadline_and_second_key_bypass_stalled_writes() {
    for second in [false, true] {
        let (mut input, _input_peer) = blocked();
        let (mut output, _output_peer) = blocked();
        let result = with_pty(|master, slave| {
            let mut p = Pair::reliable();
            let held = p.begin("x");
            master.write_all(b"\x03").unwrap();
            assert_eq!(read(slave, 1), b"\x03");
            let received = Instant::now();
            let Control::Deadline(until) = p.client.interrupt(received) else {
                panic!()
            };
            assert_eq!(until, received + GRACE);
            let cancel = p.client.next_write().unwrap().unwrap();
            assert_eq!(
                input.write(&cancel).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(
                output.write(b"r").unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            let stop = if second {
                master.write_all(b"\x03").unwrap();
                assert_eq!(read(slave, 1), b"\x03");
                p.client.interrupt(Instant::now())
            } else {
                // The native timer advances without polling either blocked writer.
                std::thread::sleep(until.saturating_duration_since(Instant::now()));
                p.client.control(Instant::now())
            };
            assert_eq!(stop, Control::Terminate);
            assert_eq!(p.client.request(Action::Submit), Err(Fault::Disconnected));
            p.cell.disconnect();
            assert_eq!(p.cell.cancellation(), Some(held.ticket()));
            assert!(p.cell.finish(held, Outcome::Consumed).is_err());
            p.client.eof()
        });
        assert_eq!(result, Err(Fault::Disconnected));
        // TTY cleanup has completed while neither peer has drained.
        assert_eq!(
            input.write(b"x").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            output.write(b"x").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
