//! macOS Host adapter. Keep the Job and its non-Send RPC driver on the caller's
//! LocalSet. No inherited environment, named IPC socket, shell or VM daemon.
use super::*;
use std::future::Future;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream as Socket;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as Lines};
use tokio::net::UnixStream;
use tokio::time::{sleep, timeout};

#[derive(Clone, Debug)]
pub struct Guest {
    pub fhs: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
    pub store: PathBuf,
    pub console: PathBuf,
    pub image: String,
    pub domain: String,
    pub inventory: [u8; 32],
    pub supervisor: [u8; 32],
    pub adapter: [u8; 32],
    pub archive: [u8; 32],
}

fn signature(launcher: &Path) -> io::Result<()> {
    let verify = Command::new("/usr/bin/codesign")
        .env_clear()
        .args(["--verify", "--strict"])
        .arg(launcher)
        .output()?;
    if !verify.status.success() {
        return Err(io::Error::other("invalid launcher signature"));
    }
    let signed = Command::new("/usr/bin/codesign")
        .env_clear()
        .args(["-d", "--entitlements", "-", "--xml"])
        .arg(launcher)
        .output()?;
    if !signed.status.success() || signed.stdout.len() > 16384 {
        return Err(io::Error::other("invalid launcher entitlements"));
    }
    let mut xml = tempfile::tempfile()?;
    xml.write_all(&signed.stdout)?;
    xml.rewind()?;
    let result = Command::new("/usr/bin/plutil")
        .env_clear()
        .args(["-convert", "json", "-o", "-", "--", "-"])
        .stdin(xml)
        .output()?;
    if !result.status.success()
        || serde_json::from_slice::<serde_json::Value>(&result.stdout)?
            != serde_json::json!({"com.apple.security.virtualization":true})
    {
        return Err(io::Error::other(
            "expected only the virtualization entitlement",
        ));
    }
    Ok(())
}

fn prepare(g: &Guest, copy: bool) -> io::Result<(MacAssets, Option<tempfile::TempDir>)> {
    private(&directory(&g.state)?, 0o700)?;
    let assets = install_mac(
        &g.fhs,
        &g.cache,
        g.inventory,
        g.supervisor,
        g.adapter,
        g.archive,
    )?;
    signature(&assets.boot.launcher)?;
    let file = regular(&directory(&g.store)?, "store.tar")?;
    let bytes = file.metadata()?.len();
    if !(1..=1500 << 20).contains(&bytes) {
        return Err(io::Error::other("unsupported store size"));
    }
    let pin = Pin {
        bytes,
        sha256: g.archive,
    };
    let store = if copy {
        let tmp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .prefix(".guest-")
            .tempdir_in(&g.state)?;
        let dir = directory(tmp.path())?;
        private(&dir, 0o700)?;
        write(&dir, "store.tar", file, pin, 0o400)?;
        Some(tmp)
    } else {
        transfer(file, io::sink(), pin)?;
        None
    };
    Ok((assets, store))
}

/// Verify authorization pins, materialized assets, signature and store.
/// Does not execute a downloaded binary, create console output or boot a VM.
pub fn verify_guest(g: &Guest) -> io::Result<()> {
    prepare(g, false).map(drop)
}

struct Launcher(Child);

impl Drop for Launcher {
    fn drop(&mut self) {
        // A dropped future cannot asynchronously join another task. Force
        // termination on this uncertain path and reap before releasing files.
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn pair() -> io::Result<(UnixStream, Socket)> {
    let (parent, child) = Socket::pair()?;
    parent.set_nonblocking(true)?;
    Ok((UnixStream::from_std(parent)?, child))
}

async fn event(reader: &mut Lines<UnixStream>, name: &str, reason: &str) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    (&mut *reader)
        .take(4096)
        .read_until(b'\n', &mut line)
        .await?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::other(format!("missing launcher {name}")));
    }
    let value: serde_json::Value = serde_json::from_slice(&line)?;
    if value["event"] != name || value["reason"] != reason {
        return Err(io::Error::other(format!(
            "expected launcher {name}, received {value}"
        )));
    }
    Ok(line)
}

async fn relay(
    mut control: UnixStream,
    mut commands: UnixStream,
    mut reader: Lines<UnixStream>,
    child: &mut Launcher,
) -> io::Result<()> {
    for (byte, name) in [
        (b'R', "ready"),
        (b'B', "busy"),
        (b'I', "idle"),
        (b'Q', "draining"),
    ] {
        if control.read_u8().await? != byte {
            return Err(io::Error::other("unexpected Host command"));
        }
        commands.write_u8(byte).await?;
        let line = event(
            &mut reader,
            name,
            if byte == b'Q' { "requested" } else { "" },
        )
        .await?;
        control.write_all(&line).await?;
    }
    control
        .write_all(&event(&mut reader, "stopped", "guest").await?)
        .await?;
    if reader.read(&mut [0]).await? != 0 {
        return Err(io::Error::other("trailing launcher event"));
    }
    loop {
        if let Some(status) = child.0.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(format!("launcher exited {status}")));
            }
            break;
        }
        sleep(Duration::from_millis(5)).await;
    }
    control
        .write_all(b"{\"event\":\"exited\",\"code\":0}\n")
        .await?;
    control.shutdown().await?;
    if control.read(&mut [0]).await? != 0 {
        return Err(io::Error::other("trailing Host command"));
    }
    Ok(())
}

async fn console(mut stream: UnixStream, mut file: File) -> io::Result<()> {
    let mut buf = [0; 8192];
    let mut left = 8 << 20;
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return file.sync_all();
        }
        if n > left {
            return Err(io::Error::other("guest console limit exceeded"));
        }
        left -= n;
        file.write_all(&buf[..n])?;
    }
}

/// One authorized transaction. Success requires BOTH the outer launcher
/// result and the caller's Job result. Quarantine errors and cancellation.
pub async fn run_guest<F: Future>(
    guest: &Guest,
    run: impl FnOnce(UnixStream, UnixStream) -> F,
) -> io::Result<F::Output> {
    let g = guest.clone();
    let (assets, store) = timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || prepare(&g, true)),
    )
    .await?
    .map_err(io::Error::other)??;
    let store = store.ok_or_else(|| io::Error::other("missing staged store"))?;
    let log_dir = directory(
        guest
            .console
            .parent()
            .ok_or_else(|| io::Error::other("missing console parent"))?,
    )?;
    private(&log_dir, 0o700)?;
    let log = File::from(openat(
        &log_dir,
        guest
            .console
            .file_name()
            .ok_or_else(|| io::Error::other("missing console name"))?,
        OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::WRONLY,
        Mode::RUSR | Mode::WUSR,
    )?);
    let mut command = Command::new(&assets.boot.launcher);
    command
        .env_clear()
        .arg("--kernel")
        .arg(&assets.boot.kernel)
        .arg("--initrd")
        .arg(&assets.boot.initramfs)
        .arg("--state")
        .arg(&guest.state)
        .arg("--domain")
        .arg(&guest.domain)
        .arg("--store")
        .arg(store.path())
        .arg("--image")
        .arg(&guest.image)
        .args(["--memory-mib", "6144", "--cpus", "2", "--idle-ms", "30000"]);
    session(command, log, run).await
}

async fn session<F: Future>(
    mut cmd: Command,
    log: File,
    run: impl FnOnce(UnixStream, UnixStream) -> F,
) -> io::Result<F::Output> {
    let (rpc, peer) = pair()?;
    let (commands, input) = pair()?;
    let (events, output) = pair()?;
    let (raw, err) = pair()?;
    let fd = peer.as_raw_fd();
    if fd < 3 {
        return Err(io::Error::other("missing standard descriptors"));
    }
    cmd.arg("--rpc-fd")
        .arg(fd.to_string())
        .stdin(OwnedFd::from(input))
        .stdout(OwnedFd::from(output))
        .stderr(OwnedFd::from(err));
    // SAFETY: only async-signal-safe fcntl runs after fork. peer stays
    // open until spawn completes. Never clear CLOEXEC in the Host.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = Launcher(cmd.spawn()?);
    drop(cmd);
    drop(peer);
    let transaction = async {
        let mut reader = Lines::new(events);
        timeout(Duration::from_secs(10), async {
            for name in ["starting", "started", "connected"] {
                event(&mut reader, name, "").await?;
            }
            Ok::<_, io::Error>(())
        })
        .await??;
        let (control, endpoint) = UnixStream::pair()?;
        let (out, ()) = tokio::try_join!(
            async { Ok::<_, io::Error>(run(rpc, control).await) },
            relay(endpoint, commands, reader, &mut child)
        )?;
        Ok::<_, io::Error>(out)
    };
    // Covers the 90 s workload, reservation, startup, private wait and shutdown.
    let (out, ()) = timeout(Duration::from_secs(140), async {
        tokio::try_join!(transaction, console(raw, log))
    })
    .await??;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;
    const SCRIPT: &str = r#"
event() { printf '{"event":"%s","reason":"%s"}\n' "$1" "$2"; }
step() { read -r -n1 x && test "$x" = "$1" || exit 3; event "$2" "$3"; }
event starting
event started
event connected
echo 'ww-exit raw' >&2
step R ready
step B busy
step I idle
step Q draining requested
event stopped guest
exit "$STATUS"
"#;
    fn fake(code: &str) -> Command {
        let mut cmd = Command::new("/bin/bash");
        cmd.env_clear()
            .env("STATUS", code)
            .args(["-c", SCRIPT, "test"]);
        cmd
    }
    async fn job(_: UnixStream, control: UnixStream) -> io::Result<()> {
        let mut c = Lines::new(control);
        for (byte, name) in [
            (b'R', "ready"),
            (b'B', "busy"),
            (b'I', "idle"),
            (b'Q', "draining"),
        ] {
            c.get_mut().write_u8(byte).await?;
            event(&mut c, name, if byte == b'Q' { "requested" } else { "" }).await?;
        }
        event(&mut c, "stopped", "guest").await?;
        let mut s = String::new();
        c.read_line(&mut s).await?;
        assert_eq!(s, "{\"event\":\"exited\",\"code\":0}\n");
        Ok(())
    }
    #[tokio::test(flavor = "current_thread")]
    async fn relay_waits_and_preserves_console() -> io::Result<()> {
        let mut file = tempfile::tempfile()?;
        session(fake("0"), file.try_clone()?, job).await??;
        file.rewind()?;
        let mut s = String::new();
        file.read_to_string(&mut s)?;
        assert_eq!(s, "ww-exit raw\n");
        assert!(session(fake("7"), tempfile::tempfile()?, job)
            .await
            .is_err());
        Ok(())
    }
    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_reaps_before_return() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let pidfile = dir.path().join("pid");
        let mut cmd = Command::new("/bin/bash");
        cmd.env_clear().env("PIDFILE", &pidfile).args([
            "-c",
            &format!("echo $$ > \"$PIDFILE\"\n{SCRIPT}"),
            "test",
        ]);
        let stopped = timeout(
            Duration::from_millis(500),
            session(cmd, tempfile::tempfile()?, |a, b| async move {
                let _keep = (a, b);
                std::future::pending::<()>().await
            }),
        )
        .await;
        assert!(stopped.is_err());
        let pid = std::fs::read_to_string(pidfile)?
            .trim()
            .parse::<i32>()
            .unwrap();
        // SAFETY: signal zero tests existence only.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        Ok(())
    }
}
