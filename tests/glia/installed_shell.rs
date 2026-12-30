//! Drive the installed CLI on private terminals against one isolated Host.
//! Only the terminal emulator and signing credentials belong to the test.
use super::*;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::Child;
use std::time::Instant;

#[expect(
    dead_code,
    reason = "The transcript reads a live PTY instead of draining to EOF"
)]
#[path = "../support/terminal.rs"]
mod terminal;

const PROMPT: &str = "# ";
const FUNCTION: &str = "- : i32 -> i32 = <fun>";
const ANSWER: &str = "- : i32 = 42";
const LIMIT: Duration = Duration::from_secs(30);
const INTERRUPTED: &str = "error: the operation was interrupted before it finished\n  = help: Try again when you are ready.\n";

fn attributes(file: &File) -> io::Result<libc::termios> {
    let mut attrs = std::mem::MaybeUninit::uninit();
    // SAFETY: file is a live PTY slave. Read only a successful result.
    unsafe {
        if libc::tcgetattr(file.as_raw_fd(), attrs.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(attrs.assume_init())
    }
}

fn flags(file: &File) -> io::Result<i32> {
    // SAFETY: F_GETFL takes only the live descriptor.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

fn poll(file: &File, events: libc::c_short, ms: i32) -> io::Result<bool> {
    let mut entry = libc::pollfd {
        fd: file.as_raw_fd(),
        events,
        revents: 0,
    };
    // SAFETY: one live pollfd for the duration of this call.
    let ready = unsafe { libc::poll(&mut entry, 1, ms) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    Ok(ready > 0)
}

struct Session {
    name: &'static str,
    child: Child,
    master: File,
    slave: File,
    saved: libc::termios,
    flags: i32,
    pending: Vec<u8>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Reap the installed CLI even when a transcript assertion fails.
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Session {
    fn open(name: &'static str, running: &Running, confirm_paste: bool) -> Result<Self> {
        Self::open_with(name, running, confirm_paste, 120)
    }

    fn open_with(
        name: &'static str,
        running: &Running,
        confirm_paste: bool,
        columns: u16,
    ) -> Result<Self> {
        Self::open_options(name, running, confirm_paste, columns, false)
    }

    fn open_color(
        name: &'static str,
        running: &Running,
        confirm_paste: bool,
        columns: u16,
    ) -> Result<Self> {
        Self::open_options(name, running, confirm_paste, columns, true)
    }

    fn open_options(
        name: &'static str,
        running: &Running,
        confirm_paste: bool,
        columns: u16,
        color: bool,
    ) -> Result<Self> {
        let mut command = installed_cli(&running.installation);
        command
            .args(["glia", "shell", "--port"])
            .arg(running.port.to_string());
        Self::open_command(name, command, confirm_paste, columns, color)
    }

    fn open_command(
        name: &'static str,
        mut command: Command,
        confirm_paste: bool,
        columns: u16,
        color: bool,
    ) -> Result<Self> {
        let (mut master, mut slave) = terminal::open_pty();
        // Darwin adds 0x10000 to F_GETFL on the first write to a fresh
        // PTY slave. Prime and drain one byte before taking the baseline
        // so we can compare every flag without masking any changes.
        slave.write_all(b".")?;
        ensure!(poll(&master, libc::POLLIN, 1000)?, "PTY setup timed out");
        let mut probe = [0];
        master.read_exact(&mut probe)?;
        ensure!(probe == *b".", "unexpected PTY setup output");
        let nonblocking = flags(&master)? | libc::O_NONBLOCK;
        // SAFETY: master is a live descriptor for this private PTY.
        if unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, nonblocking) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let size = libc::winsize {
            ws_row: 30,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the slave and initialized winsize are valid through ioctl.
        if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let saved = attributes(&slave)?;
        let flags = flags(&slave)?;
        command.env("TERM", "xterm-256color");
        if color {
            command.env_remove("NO_COLOR");
        } else {
            command.env("NO_COLOR", "1");
        }
        let child = command
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave.try_clone()?)
            .as_std_mut()
            .spawn()?;
        let mut session = Self {
            name,
            child,
            master,
            slave,
            saved,
            flags,
            pending: Vec::new(),
        };
        session.expect("\x1b[?2004h")?;
        session.expect("\x1b[?2004$p")?;
        if confirm_paste {
            session.send(b"\x1b[?2004;1$y")?;
        } else {
            session.expect("Paste framing unavailable. Use Ctrl-G to submit.")?;
        }
        session.expect(PROMPT)?;
        ensure!(attributes(&session.slave)?.c_lflag & (libc::ICANON | libc::ECHO) == 0);
        eprintln!("{name} installed ww glia shell ready");
        Ok(session)
    }

    fn send(&mut self, mut keys: &[u8]) -> Result<()> {
        let start = Instant::now();
        while !keys.is_empty() {
            ensure!(start.elapsed() < LIMIT, "timeout writing PTY input");
            match self.master.write(keys) {
                Ok(0) => anyhow::bail!("no PTY write progress"),
                Ok(n) => keys = &keys[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    poll(&self.master, libc::POLLOUT, 100)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn expect(&mut self, marker: &str) -> Result<()> {
        let start = Instant::now();
        let mut buffer = [0; 4096];
        loop {
            if let Some(i) = self
                .pending
                .windows(marker.len())
                .position(|w| w == marker.as_bytes())
            {
                self.pending.drain(..i + marker.len());
                return Ok(());
            }
            ensure!(self.pending.len() < 64 * 1024, "excessive PTY output");
            if poll(&self.master, libc::POLLIN, 100)? {
                let n = self.master.read(&mut buffer)?;
                ensure!(n > 0, "unexpected PTY EOF");
                self.pending.extend_from_slice(&buffer[..n]);
            } else if let Some(status) = self.child.try_wait()? {
                anyhow::bail!(
                    "{} exited {status} before {marker:?}, output {:?}",
                    self.name,
                    String::from_utf8_lossy(&self.pending)
                );
            }
            ensure!(
                start.elapsed() < LIMIT,
                "{} waiting for {marker:?}, output {:?}",
                self.name,
                String::from_utf8_lossy(&self.pending)
            );
        }
    }

    fn read_until(&mut self, marker: &str) -> Result<Vec<u8>> {
        let start = Instant::now();
        let mut buffer = [0; 4096];
        loop {
            if let Some(i) = self
                .pending
                .windows(marker.len())
                .position(|w| w == marker.as_bytes())
            {
                let end = i + marker.len();
                return Ok(self.pending.drain(..end).collect());
            }
            ensure!(self.pending.len() < 64 * 1024, "excessive PTY output");
            if poll(&self.master, libc::POLLIN, 100)? {
                let n = self.master.read(&mut buffer)?;
                ensure!(n > 0, "unexpected PTY EOF");
                self.pending.extend_from_slice(&buffer[..n]);
            } else if let Some(status) = self.child.try_wait()? {
                anyhow::bail!(
                    "{} exited {status} before {marker:?}, output {:?}",
                    self.name,
                    String::from_utf8_lossy(&self.pending)
                );
            }
            ensure!(
                start.elapsed() < LIMIT,
                "{} waiting for {marker:?}, output {:?}",
                self.name,
                String::from_utf8_lossy(&self.pending)
            );
        }
    }

    fn expect_result(&mut self, result: &str) -> Result<()> {
        let rendered = result.replace('\n', "\r\n");
        self.expect(&format!("\r\n{rendered}"))?;
        self.expect(PROMPT)
    }

    fn phrase(&mut self, keys: &str, result: &str) -> Result<()> {
        self.send(keys.as_bytes())?;
        self.send(b"\r")?;
        self.expect_result(result)?;
        eprintln!("{} {keys:?} => {result:?}", self.name);
        Ok(())
    }

    fn discard(&mut self) -> Result<()> {
        self.send(b"\x03")?;
        self.expect("^C")?;
        self.expect(PROMPT)?;
        eprintln!("{} Ctrl-C discarded the draft", self.name);
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        // More than one million records after the ten doublings below.
        // Match the native Pending redraw before interrupting the initializer.
        let body = format!(
            "\x1b[200~let grow n = {}n{} + 1\x1b[201~\x07",
            "(".repeat(1024),
            ")".repeat(1024)
        );
        self.send(body.as_bytes())?;
        self.expect(&format!("\r\n{FUNCTION}\r\n"))?;
        self.expect(PROMPT)?;
        for _ in 0..10 {
            self.phrase("let grow n = grow (grow n)", FUNCTION)?;
        }
        self.send(b"let x = grow x\r")?;
        self.expect("let x = grow x")?;
        self.expect("\r\n")?;
        self.send(b"\x03")?;
        let rendered = INTERRUPTED.replace('\n', "\r\n");
        self.expect(&rendered)?;
        self.expect(PROMPT)?;
        eprintln!("{} Ctrl-C interrupted the pending initializer", self.name);
        self.phrase("double x", ANSWER)
    }

    fn close(mut self) -> Result<()> {
        self.send(b"\x04")?;
        self.expect("\x1b[?2004l")?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            ensure!(start.elapsed() < LIMIT, "Ctrl-D did not close the shell");
            std::thread::sleep(Duration::from_millis(10));
        };
        ensure!(status.success(), "shell exit {status}");
        // Darwin may set PENDIN transiently when restoring canonical mode.
        let _ = poll(&self.slave, libc::POLLIN, 0)?;
        let after = attributes(&self.slave)?;
        let saved = &self.saved;
        let name = self.name;
        assert_eq!(saved.c_iflag, after.c_iflag, "{name} input flags");
        assert_eq!(saved.c_oflag, after.c_oflag, "{name} output flags");
        assert_eq!(saved.c_cflag, after.c_cflag, "{name} control flags");
        assert_eq!(saved.c_lflag, after.c_lflag, "{name} local flags");
        assert_eq!(saved.c_cc, after.c_cc, "{name} control characters");
        assert_eq!(saved.c_ispeed, after.c_ispeed, "{name} input speed");
        assert_eq!(saved.c_ospeed, after.c_ospeed, "{name} output speed");
        assert_eq!(self.flags, flags(&self.slave)?, "{name} descriptor flags");
        eprintln!(
            "{} Ctrl-D exit 0, termios and descriptor flags restored, paste disabled",
            self.name
        );
        Ok(())
    }
}

fn unbound(revision: u32, source: &str, column: usize, carets: &str) -> String {
    format!(
        "error: this name is not defined in this scope\n  --> source revision {revision}, line 1, column {column}\n   |\n 1 | {source}\n   | {}{}\n  = help: Check the spelling, or define the name before using it.\n",
        " ".repeat(column - 1),
        carets
    )
}

fn mismatch(
    revision: u32,
    source: &str,
    actual: &str,
    expected: &str,
    column: usize,
    carets: &str,
    help: &str,
) -> String {
    format!(
        "error: this expression has type `{actual}`, but `{expected}` is required\n  --> source revision {revision}, line 1, column {column}\n   |\n 1 | {source}\n   | {}{}\n  = help: {help}\n",
        " ".repeat(column - 1),
        carets
    )
}

/// Clear the persisted shell history in the fixture's disposable
/// installation. The installation receipt must exist, so this can never
/// delete a developer's real history file.
fn reset_history(running: &Running) {
    let root = running.installation.join(".ww");
    assert!(
        root.join("installation.json").is_file(),
        "history reset requires a disposable installed home"
    );
    let _ = fs::remove_file(root.join("shell-history"));
}

fn enter_after_correction(running: &Running) -> Result<()> {
    for (name, prefix, suffix) in [
        ("typed", "", ""),
        ("pasted", "\x1b[200~", "\x1b[201~"),
        ("recalled", "\x1b[A\x15", ""), // Up, then clear the recalled text.
    ] {
        // The persisted history is per Unix user: start each variant from an
        // empty history so the recalled case sees no prior entries.
        reset_history(running);
        let mut s = Session::open(name, running, true)?;
        s.phrase(
            "let square = x * x",
            &unbound(1, "let square = x * x", 14, "^"),
        )?;
        s.expect("let square = x * x")?;
        // Insert the missing parameter into the rejected draft, then Ctrl-E, Enter.
        s.send(&b"\x1b[D".repeat(8))?;
        s.phrase(" x\x05", FUNCTION)?;

        let definition = "let double x = x*2";
        if !prefix.is_empty() {
            // Even after the text fits on one line, Enter must only edit.
            s.send(format!("{prefix}{definition}{suffix}\r\r\r\r").as_bytes())?;
            s.expect("let double x = x*2\\n\\n\\n\\n")?;
            s.expect("Ctrl-G submit")?;
            s.discard()?;
            // Neither the binding nor a submission revision was consumed.
            s.phrase("double 21", &unbound(3, "double 21", 1, "^^^^^^"))?;
            s.discard()?;
        }
        s.phrase(definition, FUNCTION)?;
        s.phrase("double 21", ANSWER)?;
        s.close()?;
    }
    Ok(())
}

fn transcript(running: &Running) -> Result<()> {
    let mut a = Session::open("A", running, true)?;
    a.phrase("let x = 21", "- : i32 = 21")?;
    a.phrase("let double x = x * 2", FUNCTION)?;
    a.phrase("double x", ANSWER)?;
    a.phrase(
        "double ()",
        &mismatch(
            4,
            "double ()",
            "unit",
            "i32",
            8,
            "^^",
            "Use an expression with type `i32`.",
        ),
    )?;
    // The failed draft must stay editable. Replace just the two parentheses.
    a.phrase("\x7f\x7fx", ANSWER)?;
    eprintln!("INSTALLED SESSION PASSED: 42, rejection, 42 after correcting double () to double x");

    let mut b = Session::open("B", running, true)?;
    b.phrase("x", &unbound(1, "x", 1, "^"))?;
    b.discard()?;
    b.phrase("let x = 7", "- : i32 = 7")?;
    a.send(b"let x = 0")?;
    a.expect("let x = 0")?;
    a.discard()?;
    a.phrase("double x", ANSWER)?;
    a.interrupt()?;
    a.close()?;
    b.phrase("x", "- : i32 = 7")?;
    b.close()?;

    // A terminal without a mode report cannot authorize Enter, even after
    // resetting the draft. Observe the actual newline before explicit Submit.
    let mut c = Session::open("C", running, false)?;
    c.send(b"let x = 7\r")?;
    c.expect("  let x = 7\\n")?;
    c.expect("Ctrl-G submit")?;
    c.discard()?;
    // The unconfirmed session stays explicit-mode after discarding a draft.
    c.expect("Ctrl-G submit")?;
    c.send(b"6 * 7\r")?;
    c.expect("  6 * 7\\n")?;
    c.expect("Ctrl-G submit")?;
    c.send(b"\x07")?;
    c.expect(&format!("\r\n{ANSWER}\r\n"))?;
    c.expect(PROMPT)?;
    eprintln!("C unconfirmed paste mode, Enter edited after reset, Ctrl-G submitted 42");
    c.close()?;
    enter_after_correction(running)?;
    unicode_edit(running)?;
    history_search(running)?;
    delayed_paste_opener(running)?;
    highlighting(running)?;
    diagnostic_presentation(running)?;
    integrated_experience(running)
}

fn integrated_experience(running: &Running) -> Result<()> {
    reset_history(running);
    let mut s = Session::open_color("integrated", running, true, 80)?;

    s.send(b"let double x = x * 2")?;
    s.expect(
        "# \x1b[1;34mlet\x1b[0m double x \x1b[36m=\x1b[0m x \x1b[36m*\x1b[0m \x1b[35m2\x1b[0m",
    )?;
    s.send(b"\r")?;
    s.expect_result(FUNCTION)?;

    s.send(b"double ()")?;
    s.send(b"\r")?;
    s.expect("\x1b[1;31merror: this expression has type `unit`, but `i32` is required\x1b[0m\r\n")?;
    s.expect("\x1b[2;36m  = help: Use an expression with type `i32`.\x1b[0m\r\n")?;
    s.expect(PROMPT)?;
    s.send(b"\x7f\x7f21")?;
    s.expect("# double \x1b[35m21\x1b[0m")?;
    s.send(b"\r")?;
    s.expect_result(ANSWER)?;

    s.send(b"\x1b[A")?;
    s.expect("  double \x1b[35m21\x1b[0m")?;
    s.send(b"\x1b[A")?;
    s.expect(
        "  \x1b[1;34mlet\x1b[0m double x \x1b[36m=\x1b[0m x \x1b[36m*\x1b[0m \x1b[35m2\x1b[0m",
    )?;
    s.send(b"\x1b[B")?;
    s.expect("  double \x1b[35m21\x1b[0m")?;
    s.send(b"\x1b[B")?;
    s.expect(PROMPT)?;

    s.send(b"\x12")?;
    s.expect("^R double 21")?;
    s.send(b"let")?;
    s.expect("^R let -> let double x = x * 2")?;
    s.send(b"\r")?;
    s.expect(
        "  \x1b[1;34mlet\x1b[0m double x \x1b[36m=\x1b[0m x \x1b[36m*\x1b[0m \x1b[35m2\x1b[0m",
    )?;
    s.discard()?;

    s.send(b"\x1b[200~let pasted = 3\x1b[201~")?;
    s.expect("  \x1b[1;34mlet\x1b[0m pasted \x1b[36m=\x1b[0m \x1b[35m3\x1b[0m")?;
    s.discard()?;

    s.send("let s = \"界e\u{301}\"".as_bytes())?;
    s.expect("# \x1b[1;34mlet\x1b[0m s \x1b[36m=\x1b[0m \x1b[32m\"界e\u{301}\"\x1b[0m")?;
    s.send(b"\x1b[D\x7f\x1b[C")?;
    s.expect("# \x1b[1;34mlet\x1b[0m s \x1b[36m=\x1b[0m \x1b[32m\"界\"\x1b[0m")?;
    s.discard()?;

    s.send(b"\x1b")?;
    std::thread::sleep(Duration::from_millis(150));
    s.send(b"[1, 2]")?;
    s.expect("# [\x1b[35m1\x1b[0m, \x1b[35m2\x1b[0m]")?;
    s.discard()?;

    s.send(b"let z = \"unterminated")?;
    s.expect("# \x1b[1;34mlet\x1b[0m z \x1b[36m=\x1b[0m \x1b[32m\"unterminated\x1b[0m")?;
    s.discard()?;

    s.close()?;
    eprintln!(
        "integrated highlighting, diagnostics, history, Unicode, paste, escape and incomplete input passed"
    );
    Ok(())
}

fn highlighting(running: &Running) -> Result<()> {
    let mut s = Session::open_color("highlighting", running, true, 80)?;
    s.send("let value = 21 + \"界e\u{301}\"".as_bytes())?;
    s.expect(
        "# \x1b[1;34mlet\x1b[0m value \x1b[36m=\x1b[0m \x1b[35m21\x1b[0m \x1b[36m+\x1b[0m \x1b[32m\"界e\u{301}\"\x1b[0m",
    )?;
    eprintln!(
        "highlighting capture: # \x1b[1;34mlet\x1b[0m value \x1b[36m=\x1b[0m \x1b[35m21\x1b[0m \x1b[36m+\x1b[0m \x1b[32m\"界e\u{301}\"\x1b[0m"
    );
    s.discard()?;

    // Tab is the completion key; paste carries a literal tab to exercise
    // the shared tab-stop expansion.
    s.send(b"\x1b[200~let total\t= 2 * 21\x1b[201~")?;
    s.expect(
        "  \x1b[1;34mlet\x1b[0m total   \x1b[36m=\x1b[0m \x1b[35m2\x1b[0m \x1b[36m*\x1b[0m \x1b[35m21\x1b[0m",
    )?;
    s.discard()?;

    s.send("let flag = true || false && f | g".as_bytes())?;
    s.expect(
        "\x1b[1;34mtrue\x1b[0m \x1b[36m||\x1b[0m \x1b[1;34mfalse\x1b[0m \x1b[36m&&\x1b[0m f \x1b[36m|\x1b[0m g",
    )?;
    s.discard()?;

    s.send("match Some x { case None -> [1, ..rest] case Some y -> y }".as_bytes())?;
    s.expect(
        "\x1b[1;34mmatch\x1b[0m \x1b[1;34mSome\x1b[0m x { \x1b[1;34mcase\x1b[0m \x1b[1;34mNone\x1b[0m \x1b[36m->\x1b[0m [\x1b[35m1\x1b[0m, \x1b[36m..\x1b[0mrest] \x1b[1;34mcase\x1b[0m \x1b[1;34mSome\x1b[0m y \x1b[36m->\x1b[0m y }",
    )?;
    s.discard()?;

    s.send("let x = \"unterminated".as_bytes())?;
    s.expect("# \x1b[1;34mlet\x1b[0m x \x1b[36m=\x1b[0m \x1b[32m\"unterminated\x1b[0m")?;
    s.discard()?;

    s.phrase("let x = 21", "- : i32 = 21")?;
    s.close()?;
    eprintln!(
        "installed highlighting preserved palette, incomplete input, explicit submission and terminal restoration"
    );
    Ok(())
}

fn delayed_paste_opener(running: &Running) -> Result<()> {
    let mut s = Session::open("delayed", running, true)?;
    s.send(b"\x1b")?;
    std::thread::sleep(std::time::Duration::from_millis(200));
    s.send(b"[200~6 * 7\r\x1b[201~")?;
    s.expect("  6 * 7\\r")?;
    s.discard()?;
    s.phrase("6 * 7", "- : i32 = 42")?;
    s.close()?;
    eprintln!("split paste opener after Escape timeout stayed paste-only and did not submit");
    Ok(())
}

fn send_and_capture_diagnostic(session: &mut Session, source: &str) -> Result<Vec<u8>> {
    // Paste carries the literal tabs in the source (Tab is the completion
    // key); paste framing requires the explicit submit key.
    session.send(format!("\x1b[200~{source}\x1b[201~").as_bytes())?;
    session.send(b"\x07")?;
    session.expect("\r\n")?;
    // A rejected pasted draft stays in multiline mode: its trailing redraw
    // uses the continuation prompt rather than the single-line prompt.
    session.read_until("\r\x1b[2K  ")
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            while let Some(&next) = chars.peek() {
                chars.next();
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn diagnostic_presentation(running: &Running) -> Result<()> {
    use unicode_width::UnicodeWidthStr;

    let mut syntax = Session::open("diagnostic-syntax", running, true)?;
    syntax.send(b"1 + )\r")?;
    syntax.expect("bytes 4..5: 1:5: expected an operand")?;
    syntax.expect("found \")\"\r\n")?;
    syntax.expect(PROMPT)?;
    syntax.phrase("\x7f2", "- : i32 = 3")?;
    syntax.close()?;
    eprintln!("shell-owned syntax admission failure stayed editable and corrected to 3");

    let mut color = Session::open_color("diagnostic-color", running, true, 80)?;
    color.send(b"x\r")?;
    color.expect("\x1b[1;31merror: this name is not defined in this scope\x1b[0m\r\n")?;
    color.expect(
        "\x1b[2;36m  = help: Check the spelling, or define the name before using it.\x1b[0m\r\n",
    )?;
    color.expect(PROMPT)?;
    color.discard()?;
    color.close()?;
    eprintln!("diagnostic styling, resets and NO_COLOR plain output passed");

    let wide_source = "let s = \"\u{202e}\u{feff}界😀e\u{301}\"\t+ missing";
    let mut wide = Session::open("diagnostic-unicode", running, true)?;
    let raw = send_and_capture_diagnostic(&mut wide, wide_source)?;
    let raw_text = String::from_utf8_lossy(&raw);
    ensure!(
        !raw_text.contains("\x1b[1;31m") && !raw_text.contains("\x1b[2;36m"),
        "NO_COLOR session emitted diagnostic styling: {raw_text:?}"
    );
    let text = strip_ansi(&raw_text);
    let lines: Vec<&str> = text.split("\r\n").collect();
    let source_line = lines
        .iter()
        .find(|line| line.starts_with(" 1 | "))
        .context("missing source excerpt")?;
    let marker_line = lines
        .iter()
        .find(|line| line.starts_with("   | "))
        .context("missing marker row")?;
    let source_body = source_line.strip_prefix(" 1 | ").unwrap();
    let marker_body = marker_line.strip_prefix("   | ").unwrap();
    let quote = source_body.find('"').context("missing error site")?;
    let closing = source_body[quote + 1..]
        .find('"')
        .context("missing closing quote")?
        + quote
        + 1;
    let marker = marker_body.find('^').context("missing marker")?;
    ensure!(
        UnicodeWidthStr::width(&source_body[..quote])
            == UnicodeWidthStr::width(&marker_body[..marker]),
        "marker misaligned: {source_line:?} / {marker_line:?}"
    );
    let carets = marker_body[marker..]
        .chars()
        .take_while(|ch| *ch == '^')
        .count();
    let literal_width = UnicodeWidthStr::width(&source_body[quote..=closing]);
    ensure!(
        carets == literal_width,
        "marker width {carets} != literal width {literal_width}: {source_line:?} / {marker_line:?}"
    );
    ensure!(!source_body.contains('\t'), "raw tab reached terminal");
    ensure!(
        source_body.contains("\"\\u{202e}\\u{feff}界😀e\u{301}\" + missing"),
        "unexpected Unicode source excerpt: {source_body:?}"
    );
    ensure!(
        text.contains("\\u{202e}") && text.contains("\\u{feff}"),
        "escaped bidi/BOM missing: {text:?}"
    );
    ensure!(
        !text.contains('\u{202e}') && !text.contains('\u{feff}'),
        "raw bidi/BOM reached terminal: {text:?}"
    );
    wide.discard()?;
    wide.close()?;

    let narrow_source = "let s = \"\u{202e}\u{feff}界😀e\u{301}\"\t+ missing";
    let mut narrow = Session::open_with("diagnostic-narrow", running, true, 16)?;
    let raw = send_and_capture_diagnostic(&mut narrow, narrow_source)?;
    let raw_text = String::from_utf8_lossy(&raw);
    let text = strip_ansi(&raw_text);
    let diagnostic: Vec<&str> = text
        .split("\r\n")
        .filter(|line| {
            line.starts_with("error:")
                || line.starts_with("  -->")
                || line.starts_with("   |")
                || line.starts_with(" 1 |")
                || line.starts_with("  = help:")
        })
        .collect();
    ensure!(diagnostic.len() >= 5, "missing diagnostic lines: {text:?}");
    for line in &diagnostic {
        ensure!(
            UnicodeWidthStr::width(*line) <= 15,
            "narrow line exceeds terminal budget: {line:?}"
        );
        ensure!(
            !line.chars().any(char::is_control),
            "raw control in narrow line: {line:?}"
        );
        ensure!(
            !line.contains('\u{202e}') && !line.contains('\u{feff}'),
            "raw bidi/BOM in narrow line: {line:?}"
        );
    }
    ensure!(
        diagnostic
            .iter()
            .any(|line| line.starts_with(" 1 |") && line.ends_with("...")),
        "narrow source excerpt was not clipped: {diagnostic:?}"
    );
    ensure!(
        diagnostic
            .iter()
            .any(|line| line.starts_with("   |") && line.ends_with("...")),
        "narrow marker row was not clipped: {diagnostic:?}"
    );
    narrow.discard()?;
    narrow.close()?;
    eprintln!("diagnostic Unicode alignment, narrow clipping, escaping and restoration passed");
    Ok(())
}

fn unicode_edit(running: &Running) -> Result<()> {
    let mut s = Session::open("unicode", running, true)?;
    let text = "界👍🏽👨\u{200d}👩\u{200d}👧\u{200d}👦🇺🇸";
    s.send(text.as_bytes())?;
    s.expect(&format!("# {text}"))?;
    s.send(b"\x1b[D")?;
    s.send(b"\x1b[3~")?;
    s.expect("# 界👍🏽👨\u{200d}👩\u{200d}👧\u{200d}👦")?;
    s.send(b"\x7f")?;
    s.expect("# 界👍🏽")?;
    s.send(b"\x7f")?;
    s.expect("# 界")?;
    s.send(b"\x7f")?;
    s.expect(PROMPT)?;
    s.send("e\u{301}x".as_bytes())?;
    s.expect("# e\u{301}x")?;
    s.send(b"\x1b[D\x1b[D")?;
    s.send(b"\x04")?;
    s.expect("# x")?;
    s.send(b"\x04")?;
    s.expect(PROMPT)?;
    s.close()?;
    eprintln!("unicode grapheme movement, deletion, Ctrl-D and combining mark passed");

    let mut narrow = Session::open_with("unicode-narrow", running, true, 12)?;
    narrow.send("界界界界界x".as_bytes())?;
    narrow.expect("# 界界界界x")?;
    narrow.send(b"\x7f")?;
    narrow.expect("# 界界界界")?;
    narrow.discard()?;
    narrow.close()?;
    eprintln!("unicode narrow viewport keeps whole wide clusters and restores terminal");
    Ok(())
}

fn history_search(running: &Running) -> Result<()> {
    // Start from an empty persisted history so navigation and search see
    // exactly the entries this session submits.
    reset_history(running);
    let mut s = Session::open("history", running, true)?;
    s.phrase("let x = 21", "- : i32 = 21")?;
    s.phrase("let y = 7", "- : i32 = 7")?;

    s.send(b"draft")?;
    s.expect("# draft")?;
    s.send(b"\x1b[D\x1b[D")?;
    s.expect("# draft")?;
    s.send(b"\x1b[A")?;
    s.expect("  let y = 7")?;
    s.send(b"\x1b[A")?;
    s.expect("  let x = 21")?;
    s.send(b"\x1b[B")?;
    s.expect("  let y = 7")?;
    s.send(b"\x1b[B")?;
    s.expect("  draft")?;
    s.send(b"X")?;
    s.expect("  draXft")?;
    s.discard()?;

    s.send(b"\x12")?;
    s.expect("^R let y = 7")?;
    s.send(b"\x12")?;
    s.expect("^R let x = 21")?;
    s.send(b"let x")?;
    s.expect("^R let x -> let x = 21")?;
    s.send(b"\x1b")?;
    s.expect(PROMPT)?;

    s.send(b"\x12")?;
    s.expect("^R let y = 7")?;
    s.send(b"\x1b[200~let x\x1b[201~")?;
    s.expect("^R let x -> let x = 21")?;
    s.send(b"\x1b")?;
    s.expect(PROMPT)?;

    s.send(b"draft")?;
    s.expect("# draft")?;
    s.send(b"\x12")?;
    s.expect("^R let y = 7")?;
    s.send(b"\x03")?;
    s.expect("^C")?;
    s.expect(PROMPT)?;

    s.phrase("let x = 22", "- : i32 = 22")?;
    s.send(b"\x12")?;
    s.expect("^R let x = 22")?;
    s.send(b"21")?;
    s.expect("^R 21 -> let x = 21")?;
    s.send(b"\r")?;
    s.expect("  let x = 21")?;
    s.discard()?;
    s.phrase("x", "- : i32 = 22")?;
    s.close()?;

    // History is per Unix user: another session of the same user searches
    // the persisted entries.
    let mut other = Session::open("history-other", running, true)?;
    other.send(b"\x12")?;
    other.expect("^R ")?;
    other.send(b"let y")?;
    other.expect("^R let y -> let y = 7")?;
    other.send(b"\x1b")?;
    other.expect(PROMPT)?;
    other.close()?;
    eprintln!(
        "history navigation, cursor restoration, search cancellation, paste safety, no submission and per-user persistence passed"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a paired Host, source policy, shell Cell and isolated Kubo"]
async fn interactive() -> Result<()> {
    let host = std::env::var_os("WW_GLIA_DEV_HOST").context("provide the matching Host binary")?;
    let host = Path::new(&host);
    let output = tempfile::tempdir()?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let (control, shell, trust) =
        build_pair(output.path(), host, &kubo, Image::Glia, Image::Shell)?;
    let six = &control.descriptor;
    let eight = &shell.descriptor;
    ensure!(
        six.hosts == eight.hosts
            && six.deployment.files.len() == production_file_count()
            && eight.deployment.files.len() == production_file_count()
    );
    for file in six.deployment.artifacts() {
        // The shell image pins the source policy at boot/auth.wasm; the
        // control image keeps the stock manifest's owner policy.
        if file.path == "fhs/boot/auth.wasm" {
            continue;
        }
        ensure!(eight.deployment.files.contains(file));
    }
    measure_tools(eight)?;
    measure_library(eight)?;
    for (path, source) in [SOURCE_POLICY, SHELL] {
        let file = eight
            .deployment
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .context("missing signed policy or shell")?;
        let bytes = fs::read(source)?;
        ensure!(file.size <= cell::sched::MAX_COMPONENT_BYTES as u64);
        file.verify(&bytes)?;
        eprintln!(
            "/{path} {} bytes sha256={} bytecode={}",
            file.size,
            hex::encode(file.sha256),
            cell::routing_key::derive(&bytes)
        );
    }

    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    install(&shell, host, &home, &trust, &kubo).await?;
    let mut running = Running::boot(&home, &kubo, None).await?;
    let result = async {
        running.verify(&kubo, &shell, None).await?;
        running.check(&home, &["auth", "check"], None).await?;
        transcript(&running)?;
        running.verify(&kubo, &shell, None).await?;
        shell.installed(&home, host)
    }
    .await;
    running.child.kill().await?;
    result
}

#[tokio::test]
#[ignore = "requires paired source and shell pins, accepted program execution and isolated Kubo"]
async fn host_profile() -> Result<()> {
    ensure!(option_env!("WW_GLIA_RUN_ACCEPTED") == Some("1"));
    ensure!(option_env!("WW_GLIA_PROGRAM_CID").is_none());
    installed_profile(true).await
}

#[tokio::test]
#[ignore = "requires paired source and shell pins without execution authorization and isolated Kubo"]
async fn compile_only_profile() -> Result<()> {
    ensure!(option_env!("WW_GLIA_RUN_ACCEPTED").is_none());
    ensure!(option_env!("WW_GLIA_PROGRAM_CID").is_none());
    installed_profile(false).await
}

#[tokio::test]
#[ignore = "requires isolated Kubo and an unpinned Host with the stock FHS"]
async fn stock_personal() -> Result<()> {
    ensure!(
        option_env!("WW_GLIA_SOURCE_POLICY_SHA256").is_none()
            && option_env!("WW_GLIA_SHELL_SHA256").is_none()
            && option_env!("WW_GLIA_PROGRAM_CID").is_none()
            && option_env!("WW_GLIA_RUN_ACCEPTED").is_none(),
        "stock personal installation requires an unpinned build"
    );
    let development_host = std::env::var_os("WW_GLIA_DEV_HOST").map(std::path::PathBuf::from);
    let host = development_host
        .as_deref()
        .unwrap_or_else(|| Path::new(env!("CARGO_BIN_EXE_ww")));
    let output = tempfile::tempdir()?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let signer = SigningKey::from_bytes(&rand::random());
    let channel = ww::ipns::canonical_name(
        libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id(),
    );
    let stock = build(
        &output.path().join("stock"),
        host,
        &signer,
        &channel,
        Provenance {
            repository: SOURCE_REPOSITORY.into(),
            revision: env!("WW_BUILD_GIT_SHA").into(),
            builder: "glia-personal-package".into(),
        },
        Image::Glia,
        &kubo,
    )?;
    let installation = tempfile::tempdir()?;
    let home = installation.path().canonicalize()?;
    install(&stock, host, &home, &keyring(&signer), &kubo).await?;
    let mut running = Running::boot(&home, &kubo, None).await?;
    running.verify(&kubo, &stock, None).await?;
    running.check(&home, &["auth", "check"], None).await?;
    running.check(&home, &["stat"], None).await?;
    tokio::task::LocalSet::new()
        .run_until(running.login(&ww::keys::generate()?, LoginStatus::Denied))
        .await?;
    let owner = ww::keys::load(
        home.join(".ww/identity")
            .to_str()
            .context("identity path")?,
    )?;
    tokio::task::LocalSet::new()
        .run_until(running.inspect(
            &owner,
            LoginStatus::Granted,
            Some((true, &["glia.shell", "glia.source", "glia.wat"])),
        ))
        .await?;
    fs::write(home.join("copy.wat"), include_bytes!("abi/copy-byte.wat"))?;
    let port = running.port.to_string();
    let wat = timeout(
        BOOT_TIMEOUT,
        installed_cli(&home)
            .args([
                "glia",
                "compile",
                "--port",
                &port,
                "--from-wat",
                "copy.wat",
                "-o",
                "copy.wasm",
            ])
            .output(),
    )
    .await??;
    ensure!(
        wat.status.success()
            && wasmparser::Parser::is_component(&fs::read(home.join("copy.wasm"))?),
        "WAT assembly failed: {wat:?}"
    );
    let named = timeout(
        BOOT_TIMEOUT,
        installed_cli(&home)
            .args(["run", "--port", &port, "welcome"])
            .output(),
    )
    .await??;
    ensure!(
        named.status.success() && !named.stdout.is_empty(),
        "named command failed: {named:?}"
    );
    exercise_profile(&running, true, true).await?;
    running.child.kill().await?;
    selective_policy(&home, &kubo).await?;

    // Overriding one signed tool must not affect login or unrelated roles.
    let overlay = output.path().canonicalize()?.join("overlay");
    fs::create_dir_all(overlay.join("bin/glia"))?;
    let frontend = "bin/glia/frontend.wasm";
    let mut bytes = fs::read(home.join(".ww/fhs").join(frontend))?;
    bytes[0] ^= 1;
    fs::write(overlay.join(frontend), bytes)?;
    let mut changed = Running::boot(&home, &kubo, Some(&overlay)).await?;
    changed.check(&home, &["stat"], None).await?;
    let port = changed.port.to_string();
    fs::write(
        home.join("hello.glia"),
        include_bytes!("../../glia/frontend/tests/fixtures/emission/hello-world.glia"),
    )?;
    let denied = timeout(
        BOOT_TIMEOUT,
        installed_cli(&home)
            .args([
                "glia",
                "compile",
                "--port",
                &port,
                "hello.glia",
                "-o",
                "denied.wasm",
            ])
            .output(),
    )
    .await??;
    ensure!(
        !denied.status.success()
            && String::from_utf8_lossy(&denied.stderr)
                .contains("installed application unavailable")
            && !home.join("denied.wasm").exists(),
        "substituted frontend: {denied:?}"
    );
    let assembled = timeout(
        BOOT_TIMEOUT,
        installed_cli(&home)
            .args([
                "glia",
                "compile",
                "--port",
                &port,
                "--from-wat",
                "copy.wat",
                "-o",
                "other.wasm",
            ])
            .output(),
    )
    .await??;
    ensure!(
        assembled.status.success(),
        "WAT should not need frontend: {assembled:?}"
    );
    changed.child.kill().await?;

    fs::create_dir(overlay.join("boot"))?;
    fs::copy("target/glia/source-policy.wasm", overlay.join(POLICY.0))?;
    let mut unpaired = Running::boot(&home, &kubo, Some(&overlay)).await?;
    tokio::task::LocalSet::new()
        .run_until(unpaired.inspect(&owner, LoginStatus::Granted, Some((false, &[]))))
        .await?;
    unpaired.child.kill().await?;
    Ok(())
}

async fn selective_policy(home: &Path, kubo: &Kubo) -> Result<()> {
    let layer = tempfile::tempdir()?;
    let overlay = layer.path().canonicalize()?;
    fs::create_dir(overlay.join("boot"))?;
    fs::create_dir(overlay.join("etc"))?;
    fs::copy("target/policy-cell/policy.wasm", overlay.join(POLICY.0))?;
    let alice = ww::keys::generate()?;
    let bob = ww::keys::generate()?;
    let mut users = Vec::new();
    for key in [&alice, &bob] {
        users.push(hex::encode(
            authority::UserId::from_public_key(&key.verifying_key())?.to_bytes(),
        ));
    }
    for key in [&alice, &ww::keys::generate()?, &bob, &ww::keys::generate()?] {
        users.push(hex::encode(key.verifying_key().to_bytes()));
    }
    fs::write(overlay.join("etc/users"), users.join(" "))?;
    fs::write(overlay.join("etc/mode"), "applications")?;
    let mut running = Running::boot(home, kubo, Some(&overlay)).await?;
    running
        .check(home, &["auth", "check"], Some("authentication denied"))
        .await?;
    let client = tempfile::tempdir()?;
    let work = client.path().canonicalize()?;
    fs::write(
        work.join("hello.glia"),
        include_bytes!("../../glia/frontend/tests/fixtures/emission/hello-world.glia"),
    )?;
    fs::write(work.join("copy.wat"), include_bytes!("abi/copy-byte.wat"))?;
    for (key, source) in [(&alice, true), (&bob, false)] {
        let role = if source { "glia.source" } else { "glia.wat" };
        tokio::task::LocalSet::new()
            .run_until(running.inspect(
                key,
                LoginStatus::Granted,
                Some((false, &[role, "service"])),
            ))
            .await?;
        let identity = work.join(".ww/identity");
        if identity.exists() {
            fs::remove_file(&identity)?;
        }
        ww::keys::save(key, &identity)?;
        let target = format!("/ip4/127.0.0.1/tcp/{}/p2p/{}", running.port, running.pin);
        let call = async |args: &[&str]| -> Result<std::process::Output> {
            Ok(timeout(
                BOOT_TIMEOUT,
                installed_cli(home)
                    .env("HOME", &work)
                    .current_dir(&work)
                    .args(args)
                    .output(),
            )
            .await??)
        };
        let compiled = call(&[
            "glia",
            "compile",
            "--host",
            &target,
            "hello.glia",
            "-o",
            "hello.wasm",
        ])
        .await?;
        let assembled = call(&[
            "glia",
            "compile",
            "--host",
            &target,
            "--from-wat",
            "copy.wat",
            "-o",
            "copy.wasm",
        ])
        .await?;
        for (result, allowed, label) in
            [(&compiled, source, "source"), (&assembled, !source, "WAT")]
        {
            ensure!(
                result.status.success() == allowed
                    && (allowed
                        || String::from_utf8_lossy(&result.stderr)
                            .contains(&format!("lacks installed {label} grant"))),
                "{label} expected allowed={allowed}: {result:?}"
            );
        }
        if source {
            for path in ["hello.glia", "./hello.wasm"] {
                let denied = call(&["run", "--host", &target, path]).await?;
                ensure!(
                    !denied.status.success()
                        && String::from_utf8_lossy(&denied.stderr)
                            .contains("lacks execution authority"),
                    "execution not denied: {denied:?}"
                );
            }
        }
    }
    running.child.kill().await?;
    Ok(())
}

async fn installed_profile(allow_execution: bool) -> Result<()> {
    let host = std::env::var_os("WW_GLIA_DEV_HOST").context("provide the matching Host binary")?;
    let host = Path::new(&host);
    let output = tempfile::tempdir()?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let (_, shell, trust) = build_pair(output.path(), host, &kubo, Image::Glia, Image::Shell)?;
    let installation = tempfile::tempdir()?;
    let home = installation.path().canonicalize()?;
    install(&shell, host, &home, &trust, &kubo).await?;
    // Only the Host sees this malformed library module.
    let overlay = output.path().canonicalize()?.join("overlay");
    let library = overlay.join("lib/glia/stdlib");
    fs::create_dir_all(&library)?;
    fs::write(library.join("Broken.glia"), "let value = ")?;
    fs::write(library.join("answer.glia"), "pub let value = 42\n")?;
    let mut running = Running::boot(&home, &kubo, Some(&overlay)).await?;
    let result = exercise_profile(&running, allow_execution, false).await;
    running.child.kill().await?;
    result
}

async fn exercise_profile(running: &Running, allow_execution: bool, stock: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    // The client has neither a default identity nor an installed FHS.
    let client = tempfile::tempdir()?;
    let home = client.path().canonicalize()?;
    let hosts = home.join(".ww/hosts");
    fs::create_dir_all(&hosts)?;
    fs::set_permissions(home.join(".ww"), fs::Permissions::from_mode(0o700))?;
    fs::set_permissions(&hosts, fs::Permissions::from_mode(0o700))?;
    let profile = hosts.join("office");
    let key = running.installation.join(".ww/identity");
    fs::write(
        &profile,
        format!(
            "peer_id={}\naddress=/ip4/127.0.0.1/tcp/{}\ncredential={}\n",
            running.pin,
            running.port,
            key.display()
        ),
    )?;
    fs::set_permissions(profile, fs::Permissions::from_mode(0o600))?;
    let cli = || {
        let mut command = installed_cli(&running.installation);
        command.env("HOME", &home).current_dir(&home);
        command
    };
    fs::write(
        home.join("hello.glia"),
        include_bytes!("../../glia/frontend/tests/fixtures/emission/hello-world.glia"),
    )?;
    let compiled = timeout(
        BOOT_TIMEOUT,
        cli()
            .args([
                "glia",
                "compile",
                "--host",
                "office",
                "hello.glia",
                "-o",
                "hello.wasm",
            ])
            .output(),
    )
    .await??;
    ensure!(
        compiled.status.success() && compiled.stdout.is_empty(),
        "compile: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let artifact = home.join("hello.wasm");
    let bytes = fs::read(&artifact)?;
    ensure!(wasmparser::Parser::is_component(&bytes));
    if stock {
        let run = timeout(
            BOOT_TIMEOUT,
            cli()
                .args(["run", "--host", "office", "./hello.wasm"])
                .output(),
        )
        .await??;
        ensure!(
            run.status.success() && run.stdout == b"Hello, World!\n",
            "artifact execution: {run:?}"
        );
    }
    if allow_execution {
        fs::remove_file(&artifact)?;
    }
    let run = timeout(
        BOOT_TIMEOUT,
        cli()
            .args(["run", "--host", "office", "hello.glia"])
            .output(),
    )
    .await??;
    if !allow_execution {
        ensure!(
            !run.status.success()
                && run.stdout.is_empty()
                && String::from_utf8_lossy(&run.stderr)
                    .contains("launch denied: session lacks execution authority"),
            "expected execution denial after successful compilation: {run:?}"
        );
        ensure!(fs::read(artifact)? == bytes);
        return Ok(());
    }
    ensure!(
        run.status.success() && run.stdout == b"Hello, World!\n",
        "run: {run:?}"
    );
    ensure!(!home.join("hello.wasm").try_exists()?);

    if stock {
        let mut command = cli();
        command.args(["glia", "shell", "--host", "office"]);
        let mut session = Session::open_command("stock", command, true, 120, false)?;
        session.phrase("21 * 2", ANSWER)?;
        return session.close();
    }

    fs::write(
        home.join("probe.glia"),
        "let main () = let _ = Broken::value in ()",
    )?;
    let probe = timeout(
        BOOT_TIMEOUT,
        cli()
            .args(["glia", "compile", "--host", "office", "probe.glia"])
            .output(),
    )
    .await??;
    ensure!(
        !probe.status.success()
            && probe.stdout.is_empty()
            && String::from_utf8_lossy(&probe.stderr).contains("lib/glia/stdlib/Broken.glia parse"),
        "expected the Host library diagnostic: {probe:?}"
    );

    let mut command = cli();
    command.args(["glia", "shell", "--host", "office"]);
    let mut session = Session::open_command("office", command, true, 120, false)?;
    session.phrase("21 * 2", ANSWER)?;
    session.phrase("let saved = answer::value", ANSWER)?;
    session.phrase("answer::value", ANSWER)?;
    session.phrase("saved", ANSWER)?;
    session.phrase(
        "type tree { Empty Leaf i32 Branch (tree, tree) }",
        "- : unit = ()",
    )?;
    session.phrase(
        "let tree = Branch (Leaf 21, Empty)",
        "- : tree = Branch (Leaf 21, Empty)",
    )?;
    session.phrase(
        "match tree { case Branch (Leaf n, _) -> n case _ -> 0 }",
        "- : i32 = 21",
    )?;
    session.phrase("tree == Branch (Leaf 21, Empty)", "- : bool = true")?;
    session.close()
}
