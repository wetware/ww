//! Installed `~/.ww/bin/glia` forwarder acceptance against a signed
//! disposable installation. Compares the shim with direct `ww glia ...`
//! calls; installer ownership code is tested separately in PR #1337.
use super::*;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::time::Instant;

const PROMPT: &str = "# ";
const LIMIT_PTY: Duration = Duration::from_secs(30);

fn open_pty() -> (File, File) {
    use std::os::fd::FromRawFd;

    let mut master = -1;
    let mut slave = -1;
    // SAFETY: both output pointers are valid; successful descriptors are
    // transferred exactly once into owning Files below.
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(result, 0, "openpty: {}", io::Error::last_os_error());
    for descriptor in [master, slave] {
        // SAFETY: openpty returned valid descriptors.
        let result = unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) };
        assert_eq!(
            result,
            0,
            "set PTY close-on-exec: {}",
            io::Error::last_os_error()
        );
    }
    // SAFETY: openpty succeeded and returned two distinct, owned descriptors.
    unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
}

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

fn shim_command(home: &Path) -> Command {
    let mut command = Command::new(home.join(".ww/bin/glia"));
    command
        .env_clear()
        .env("HOME", home)
        .current_dir(home.join("work"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

fn shim_compile(home: &Path, port: &str) -> Command {
    let mut command = shim_command(home);
    command.arg("compile");
    if port != "2025" {
        command.args(["--port", port]);
    }
    command
}

async fn run_command(mut command: Command, input: Option<&[u8]>) -> Result<Output> {
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().context("missing command stdin")?;
        tokio::io::AsyncWriteExt::write_all(&mut stdin, input).await?;
        drop(stdin);
    }
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

fn same_output(label: &str, direct: &Output, via: &Output) -> Result<()> {
    ensure!(
        direct.status.code() == via.status.code()
            && direct.status.signal() == via.status.signal()
            && direct.stdout == via.stdout
            && direct.stderr == via.stderr,
        "{label}: direct status={} stdout={:?} stderr={:?}; shim status={} stdout={:?} stderr={:?}",
        direct.status,
        String::from_utf8_lossy(&direct.stdout),
        String::from_utf8_lossy(&direct.stderr),
        via.status,
        String::from_utf8_lossy(&via.stdout),
        String::from_utf8_lossy(&via.stderr)
    );
    Ok(())
}

async fn compare_compile(
    label: &str,
    home: &Path,
    port: &str,
    configure: impl Fn(&mut Command),
    input: Option<&[u8]>,
    destination: Option<&Path>,
) -> Result<Output> {
    if let Some(path) = destination {
        fs::write(path, ORIGINAL)?;
    }
    let mut direct = compile(home, port);
    configure(&mut direct);
    let direct = run_command(direct, input).await?;
    let direct_dest = destination.map(fs::read).transpose()?;
    if let Some(path) = destination {
        fs::write(path, ORIGINAL)?;
    }
    let mut via = shim_compile(home, port);
    configure(&mut via);
    let via = run_command(via, input).await?;
    let shim_dest = destination.map(fs::read).transpose()?;
    same_output(label, &direct, &via)?;
    ensure!(
        direct_dest == shim_dest,
        "{label}: destination bytes differ"
    );
    Ok(direct)
}

#[tokio::test]
#[ignore = "requires signed source installation, installed glia shim, isolated Kubo and free loopback port 2025"]
async fn forwarding_compile_and_arguments() -> Result<()> {
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let dest = work.join("hello.wasm");
    let shim = home.join(".ww/bin/glia");
    ensure!(
        shim.is_file()
            && !shim.is_symlink()
            && fs::metadata(&shim)?.permissions().mode() & 0o777 == 0o755
    );
    let rendered = String::from_utf8(fs::read(&shim)?)?;
    ensure!(
        rendered.contains(home.join(".ww/bin/ww").to_str().unwrap())
            && rendered.contains("exec \"$ww\" glia \"$@\""),
        "unexpected shim content"
    );

    // Source file -> -o.
    let out = compare_compile(
        "source file -o",
        &home,
        &port,
        |command| {
            command.args(["hello.glia", "-o", "hello.wasm"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(&dest)?)?;

    // Source stdin -> binary stdout, leaving the destination untouched.
    let out = compare_compile(
        "source stdin stdout",
        &home,
        &port,
        |_| {},
        Some(VALID),
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stderr.is_empty());
    validate_component(&out.stdout)?;
    ensure!(fs::read(&dest)? == ORIGINAL);

    // Source stdin -> -o.
    let out = compare_compile(
        "source stdin -o",
        &home,
        &port,
        |command| {
            command.args(["-o", "hello.wasm"]);
        },
        Some(VALID),
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(&dest)?)?;

    // Invalid source diagnostics and exit preserve destination.
    fs::write(work.join("bad.glia"), b"let main () =")?;
    let out = compare_compile(
        "invalid source",
        &home,
        &port,
        |command| {
            command.args(["bad.glia", "-o", "hello.wasm"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(
        out.status.code() == Some(1)
            && out.stdout.is_empty()
            && !out.stderr.is_empty()
            && !String::from_utf8_lossy(&out.stderr).contains("Warning:")
    );
    ensure!(fs::read(&dest)? == ORIGINAL);

    // WAT file -> -o, stdin -> binary stdout, and component WAT.
    fs::write(work.join("input.wat"), WAT_CORE)?;
    fs::write(work.join("component.wat"), WAT_COMPONENT)?;
    let out = compare_compile(
        "wat file",
        &home,
        &port,
        |command| {
            command.args(["--from-wat", "input.wat", "-o", "hello.wasm"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(&dest)?)?;
    let out = compare_compile(
        "wat stdin stdout",
        &home,
        &port,
        |command| {
            command.arg("--from-wat");
        },
        Some(WAT_CORE),
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stderr.is_empty());
    validate_component(&out.stdout)?;
    ensure!(fs::read(&dest)? == ORIGINAL);
    let out = compare_compile(
        "component wat file",
        &home,
        &port,
        |command| {
            command.args(["--from-wat", "component.wat", "-o", "hello.wasm"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(&dest)?)?;

    // Malformed WAT diagnostics and exit preserve destination.
    fs::write(work.join("bad.wat"), b"(component")?;
    let out = compare_compile(
        "malformed wat",
        &home,
        &port,
        |command| {
            command.args(["--from-wat", "bad.wat", "-o", "hello.wasm"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(
        out.status.code() == Some(1)
            && out.stdout.is_empty()
            && !out.stderr.is_empty()
            && !String::from_utf8_lossy(&out.stderr).contains("Warning:")
    );
    ensure!(fs::read(&dest)? == ORIGINAL);

    // Metacharacters in source/output argv, relative cwd, leading-dash file,
    // `--`, flags after the source, and empty-string argument preservation.
    let weird = "weird ' \" ; $(touch pwned)\n space.glia";
    fs::write(work.join(weird), VALID)?;
    let out = compare_compile(
        "metachar source",
        &home,
        &port,
        |command| {
            command.args([weird, "-o", "hello.wasm"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    ensure!(!work.join("pwned").exists());
    validate_component(&fs::read(&dest)?)?;

    let weird_out = "out ' \" \n space.wasm";
    let out = compare_compile(
        "metachar destination",
        &home,
        &port,
        |command| {
            command.args(["hello.glia", "-o", weird_out]);
        },
        None,
        Some(&work.join(weird_out)),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(work.join(weird_out))?)?;

    fs::write(work.join("-source.glia"), VALID)?;
    let out = compare_compile(
        "leading dash and --",
        &home,
        &port,
        |command| {
            command.args(["-o", "hello.wasm", "--", "-source.glia"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(&dest)?)?;

    let out = compare_compile(
        "flags after source",
        &home,
        &port,
        |command| {
            command.args(["input.wat", "-o", "hello.wasm", "--from-wat"]);
        },
        None,
        Some(&dest),
    )
    .await?;
    ensure!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    validate_component(&fs::read(&dest)?)?;

    let out = compare_compile(
        "empty argument",
        &home,
        &port,
        |command| {
            command.arg("");
        },
        None,
        None,
    )
    .await?;
    ensure!(out.stdout.is_empty());

    host.kill().await?;
    eprintln!("installed glia shim compile/argv/stream forwarding matches direct ww glia");
    Ok(())
}

async fn signal_blocked_compile(
    home: &Path,
    port: &str,
    via_shim: bool,
    signal: i32,
) -> Result<Output> {
    let (reader, _keep_open) = std::io::pipe()?;
    let mut command = if via_shim {
        shim_compile(home, port)
    } else {
        compile(home, port)
    };
    let mut child = command
        .args(["-o", "hello.wasm"])
        .stdin(reader.try_clone()?)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let flags = || -> Result<i32> {
        // SAFETY: reader remains open throughout the probe.
        let value = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
        ensure!(value >= 0);
        Ok(value)
    };
    timeout(LIMIT, async {
        while flags()? & libc::O_NONBLOCK == 0 {
            ensure!(
                child.try_wait()?.is_none(),
                "compile exited before reading stdin"
            );
            sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let pid = child.id().context("compile child exited")?;
    // SAFETY: target only this owned, unreaped child.
    ensure!(unsafe { libc::kill(pid as i32, signal) } == 0);
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

#[tokio::test]
#[ignore = "requires signed source installation, installed glia shim, isolated Kubo and free loopback port 2025"]
async fn forwarding_signals_and_exit_status() -> Result<()> {
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let dest = work.join("hello.wasm");

    // Successful child exit status and exact output.
    let direct = timeout(LIMIT, compile(&home, &port).args(["--help"]).output()).await??;
    let via = timeout(LIMIT, shim_compile(&home, &port).args(["--help"]).output()).await??;
    same_output("help", &direct, &via)?;
    ensure!(direct.status.code() == Some(0) && !direct.stdout.is_empty());

    // SIGINT is handled by the installed CLI identically through shim/direct.
    fs::write(&dest, ORIGINAL)?;
    let direct = signal_blocked_compile(&home, &port, false, libc::SIGINT).await?;
    ensure!(
        direct.status.code() == Some(1)
            && direct.stdout.is_empty()
            && !direct.stderr.is_empty()
            && !String::from_utf8_lossy(&direct.stderr).contains("Warning:")
            && fs::read(&dest)? == ORIGINAL
    );
    let via = signal_blocked_compile(&home, &port, true, libc::SIGINT).await?;
    same_output("SIGINT", &direct, &via)?;
    ensure!(fs::read(&dest)? == ORIGINAL);

    // SIGTERM terminates with the exact signal status through exec.
    fs::write(&dest, ORIGINAL)?;
    let direct = signal_blocked_compile(&home, &port, false, libc::SIGTERM).await?;
    ensure!(
        direct.status.code().is_none()
            && direct.status.signal() == Some(libc::SIGTERM)
            && direct.stdout.is_empty()
            && fs::read(&dest)? == ORIGINAL
    );
    let via = signal_blocked_compile(&home, &port, true, libc::SIGTERM).await?;
    same_output("SIGTERM", &direct, &via)?;
    ensure!(
        via.status.code().is_none()
            && via.status.signal() == Some(libc::SIGTERM)
            && fs::read(&dest)? == ORIGINAL
    );

    host.kill().await?;
    eprintln!("installed glia shim forwards signals and exact exit status");
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source installation, installed glia shim, isolated Kubo and free loopback port 2025"]
async fn forwarding_no_path_lookup_or_fallback() -> Result<()> {
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let shim = home.join(".ww/bin/glia");
    let ww = home.join(".ww/bin/ww");
    let backup = home.join(".ww/bin/ww.saved");
    let decoy = home.join("decoy");
    fs::create_dir(&decoy)?;
    let marker = home.join("decoy-invoked");
    for name in ["ww", "glia"] {
        let path = decoy.join(name);
        fs::write(
            &path,
            "#!/bin/sh\nprintf '%s\\n' \"$0\" >> \"$MARKER\"\nexit 99\n",
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    let decoy_path = format!("{}:/usr/bin:/bin", decoy.display());
    fs::write(work.join("relative.glia"), VALID)?;

    // Decoy ww/glia earlier on PATH must never be selected or executed.
    let dest = work.join("hello.wasm");
    fs::write(&dest, ORIGINAL)?;
    let mut direct = compile(&home, &port);
    direct
        .env("PATH", &decoy_path)
        .env("MARKER", &marker)
        .args(["relative.glia", "-o", "hello.wasm"]);
    let direct = run_command(direct, None).await?;
    let direct_bytes = fs::read(&dest)?;
    fs::write(&dest, ORIGINAL)?;
    let mut via = shim_compile(&home, &port);
    via.env("PATH", &decoy_path)
        .env("MARKER", &marker)
        .args(["relative.glia", "-o", "hello.wasm"]);
    let via = run_command(via, None).await?;
    same_output("relative cwd with decoy PATH", &direct, &via)?;
    ensure!(direct.status.success() && direct.stdout.is_empty() && direct.stderr.is_empty());
    ensure!(fs::read(&dest)? == direct_bytes);
    validate_component(&direct_bytes)?;
    ensure!(!marker.exists(), "decoy PATH tool was executed");

    // Help output is also independent of PATH lookup.
    let mut direct = cli(&home);
    direct
        .env("PATH", &decoy_path)
        .env("MARKER", &marker)
        .args(["glia", "compile", "--help"]);
    let direct = run_command(direct, None).await?;
    let mut via = shim_command(&home);
    via.env("PATH", &decoy_path)
        .env("MARKER", &marker)
        .args(["compile", "--help"]);
    let via = run_command(via, None).await?;
    same_output("help with decoy PATH", &direct, &via)?;
    ensure!(direct.status.success() && !direct.stdout.is_empty());
    ensure!(!marker.exists(), "decoy PATH tool was executed");

    // Missing installed ww: one bounded stderr line, exit 127, no fallback.
    fs::rename(&ww, &backup)?;
    let mut command = shim_command(&home);
    command
        .env("PATH", &decoy_path)
        .env("MARKER", &marker)
        .args(["compile", "--help"]);
    let missing = timeout(LIMIT, command.output()).await??;
    ensure!(
        missing.status.code() == Some(127) && missing.stdout.is_empty(),
        "missing ww status={} stdout={:?} stderr={:?}",
        missing.status,
        String::from_utf8_lossy(&missing.stdout),
        String::from_utf8_lossy(&missing.stderr)
    );
    let stderr = String::from_utf8(missing.stderr)?;
    ensure!(
        stderr.matches('\n').count() == 1,
        "expected one bounded stderr line, got {stderr:?}"
    );
    let line = stderr.strip_suffix('\n').context("missing newline")?;
    ensure!(!line.chars().any(char::is_control), "{line:?}");
    ensure!(line.len() <= 600, "diagnostic too long: {}", line.len());
    ensure!(
        line.starts_with("glia: installed ww is missing or not executable: ")
            && line.contains(&ww.to_string_lossy().to_string()),
        "{line}"
    );
    ensure!(!marker.exists(), "fallback PATH tool was executed");

    // Non-executable installed ww is refused identically.
    fs::rename(&backup, &ww)?;
    fs::set_permissions(&ww, fs::Permissions::from_mode(0o644))?;
    let mut command = shim_command(&home);
    command
        .env("PATH", &decoy_path)
        .env("MARKER", &marker)
        .args(["compile", "--help"]);
    let non_exec = timeout(LIMIT, command.output()).await??;
    ensure!(
        non_exec.status.code() == Some(127) && non_exec.stdout.is_empty(),
        "non-executable ww status={} stderr={:?}",
        non_exec.status,
        String::from_utf8_lossy(&non_exec.stderr)
    );
    let stderr = String::from_utf8(non_exec.stderr)?;
    ensure!(
        stderr.matches('\n').count() == 1
            && stderr.starts_with("glia: installed ww is missing or not executable: "),
        "{stderr:?}"
    );
    ensure!(!marker.exists(), "fallback PATH tool was executed");
    fs::set_permissions(&ww, fs::Permissions::from_mode(0o755))?;
    ensure!(shim.is_file());

    host.kill().await?;
    eprintln!("installed glia shim has no PATH lookup/recursion/fallback");
    Ok(())
}

pub(super) struct PtySession {
    pub(super) name: &'static str,
    pub(super) child: std::process::Child,
    pub(super) master: File,
    pub(super) slave: File,
    pub(super) saved: libc::termios,
    pub(super) flags: i32,
    pub(super) pending: Vec<u8>,
    pub(super) transcript: Vec<(bool, Vec<u8>)>,
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl PtySession {
    pub(super) fn open(
        name: &'static str,
        home: &Path,
        port: &str,
        via_shim: bool,
    ) -> Result<Self> {
        let (mut master, mut slave) = open_pty();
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
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the slave and initialized winsize are valid through ioctl.
        if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let saved = attributes(&slave)?;
        let flags = flags(&slave)?;
        let mut command = if via_shim {
            shim_command(home)
        } else {
            cli(home)
        };
        if via_shim {
            command.args(["shell", "--port", port]);
        } else {
            command.args(["glia", "shell", "--port", port]);
        }
        command.env("TERM", "xterm-256color").env("NO_COLOR", "1");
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
            transcript: Vec::new(),
        };
        session.expect("\x1b[?2004h")?;
        session.expect("\x1b[?2004$p")?;
        session.send(b"\x1b[?2004;1$y")?;
        session.expect(PROMPT)?;
        ensure!(
            attributes(&session.slave)?.c_lflag & (libc::ICANON | libc::ECHO) == 0,
            "{name}: raw mode not active"
        );
        eprintln!("{name} glia shell PTY ready");
        Ok(session)
    }

    pub(super) fn send(&mut self, mut keys: &[u8]) -> Result<()> {
        let sent = keys.to_vec();
        let start = Instant::now();
        while !keys.is_empty() {
            ensure!(start.elapsed() < LIMIT_PTY, "timeout writing PTY input");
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
        self.transcript.push((true, sent));
        Ok(())
    }

    pub(super) fn expect(&mut self, marker: &str) -> Result<()> {
        let start = Instant::now();
        let mut buffer = [0; 4096];
        loop {
            if let Some(i) = self
                .pending
                .windows(marker.len())
                .position(|window| window == marker.as_bytes())
            {
                self.pending.drain(..i + marker.len());
                return Ok(());
            }
            ensure!(self.pending.len() < 64 * 1024, "excessive PTY output");
            if poll(&self.master, libc::POLLIN, 100)? {
                let n = self.master.read(&mut buffer)?;
                ensure!(n > 0, "unexpected PTY EOF");
                self.transcript.push((false, buffer[..n].to_vec()));
                self.pending.extend_from_slice(&buffer[..n]);
            } else if let Some(status) = self.child.try_wait()? {
                anyhow::bail!(
                    "{} exited {status} before {marker:?}, output {:?}",
                    self.name,
                    String::from_utf8_lossy(&self.pending)
                );
            }
            ensure!(
                start.elapsed() < LIMIT_PTY,
                "{} waiting for {marker:?}, output {:?}",
                self.name,
                String::from_utf8_lossy(&self.pending)
            );
        }
    }

    pub(super) fn phrase(&mut self, keys: &str, result: &str) -> Result<()> {
        self.send(keys.as_bytes())?;
        self.send(b"\r")?;
        let rendered = result.replace('\n', "\r\n");
        self.expect(&format!("\r\n{rendered}"))?;
        self.expect(PROMPT)?;
        Ok(())
    }

    pub(super) fn discard(&mut self) -> Result<()> {
        self.send(b"\x03")?;
        self.expect("^C")?;
        self.expect(PROMPT)?;
        Ok(())
    }

    /// Drain whatever the PTY produces within `window`, returning those
    /// bytes. Used to assert the absence of output, such as an empty
    /// completion answer that auto-clears its menu without a trace.
    pub(super) fn drain_quiet(&mut self, window: Duration) -> Result<Vec<u8>> {
        let start = Instant::now();
        let mut drained = Vec::new();
        let mut buffer = [0; 4096];
        while start.elapsed() < window {
            if poll(&self.master, libc::POLLIN, 50)? {
                let n = self.master.read(&mut buffer)?;
                ensure!(n > 0, "unexpected PTY EOF");
                drained.extend_from_slice(&buffer[..n]);
            }
        }
        Ok(drained)
    }

    pub(super) fn write_transcript(&self, path: &Path) -> Result<()> {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (input, bytes) in &self.transcript {
            out.push_str(if *input { "> " } else { "< " });
            for &b in bytes {
                match b {
                    b'\n' => out.push_str("\\n\n"),
                    b'\r' => out.push_str("\\r"),
                    0x20..=0x7e => out.push(b as char),
                    _ => {
                        let _ = write!(out, "\\x{b:02x}");
                    }
                }
            }
            out.push('\n');
        }
        fs::write(path, out)?;
        Ok(())
    }

    pub(super) fn close(mut self) -> Result<()> {
        self.send(b"\x04")?;
        self.expect("\x1b[?2004l")?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            ensure!(start.elapsed() < LIMIT_PTY, "Ctrl-D did not close shell");
            std::thread::sleep(Duration::from_millis(10));
        };
        ensure!(status.code() == Some(0), "shell exit {status}");
        let _ = poll(&self.slave, libc::POLLIN, 0)?;
        let after = attributes(&self.slave)?;
        let saved = &self.saved;
        ensure!(saved.c_iflag == after.c_iflag, "input flags changed");
        ensure!(saved.c_oflag == after.c_oflag, "output flags changed");
        ensure!(saved.c_cflag == after.c_cflag, "control flags changed");
        ensure!(saved.c_lflag == after.c_lflag, "local flags changed");
        ensure!(saved.c_cc == after.c_cc, "control characters changed");
        ensure!(saved.c_ispeed == after.c_ispeed, "input speed changed");
        ensure!(saved.c_ospeed == after.c_ospeed, "output speed changed");
        ensure!(
            self.flags == flags(&self.slave)?,
            "descriptor flags changed"
        );
        eprintln!("{} Ctrl-D exit 0, terminal restored", self.name);
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, installed glia shim, isolated Kubo and PTY"]
async fn forwarding_shell_pty() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    ensure!(home.join(".ww/bin/glia").is_file());
    for (name, via_shim) in [("direct", false), ("shim", true)] {
        let mut session = PtySession::open(name, &home, &port, via_shim)?;
        session.phrase("let x = 42", "- : i32 = 42")?;
        session.send(b"draft")?;
        session.expect("# draft")?;
        session.discard()?;
        session.phrase("let y = 7", "- : i32 = 7")?;
        session.close()?;
    }
    host.kill().await?;
    eprintln!("installed glia shim shell PTY behavior matches direct ww glia shell");
    Ok(())
}
