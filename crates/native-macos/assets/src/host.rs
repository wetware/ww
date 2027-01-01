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
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

/// Maximum workload wall time supported by this launcher profile.
/// The Host must reject larger requests before dispatch.
pub const MAX_WALL_MILLIS: u64 = 90_000;
const SESSION_LIMIT: Duration = Duration::from_millis(MAX_WALL_MILLIS + 50_000);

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

fn store_archive(g: &Guest) -> io::Result<(File, u64)> {
    let store_dir = directory(&g.store)?;
    private(&store_dir, 0o700)?;
    let entries = std::fs::read_dir(&g.store)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    if entries.len() != 1 || entries[0] != "store.tar" {
        return Err(io::Error::other(
            "store directory must contain only store.tar",
        ));
    }
    let file = regular(&store_dir, "store.tar")?;
    private(&file, 0o400)?;
    let bytes = file.metadata()?.len();
    if !(1..=1500 << 20).contains(&bytes) {
        return Err(io::Error::other("unsupported store size"));
    }
    Ok((file, bytes))
}

fn prepare(g: &Guest, copy: bool) -> io::Result<(MacAssets, Option<tempfile::TempDir>)> {
    private(&directory(&g.state)?, 0o700)?;
    let (file, bytes) = store_archive(g)?;
    let assets = install_mac(
        &g.fhs,
        &g.cache,
        g.inventory,
        g.supervisor,
        g.adapter,
        g.archive,
    )?;
    signature(&assets.boot.launcher)?;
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

fn open_descriptors() -> io::Result<Vec<i32>> {
    let mut descriptors = Vec::new();
    for entry in std::fs::read_dir("/dev/fd")? {
        if let Ok(fd) = entry?.file_name().to_string_lossy().parse::<i32>() {
            descriptors.push(fd);
        }
    }
    descriptors.sort_unstable();
    descriptors.dedup();
    Ok(descriptors)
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
    let (command, log, lease) = timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || launch_inputs(&g)),
    )
    .await?
    .map_err(io::Error::other)??;
    session(command, log, lease, run).await
}

type Lease = (MacAssets, tempfile::TempDir);

fn launch_inputs(guest: &Guest) -> io::Result<(Command, File, Lease)> {
    let (assets, store) = prepare(guest, true)?;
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
    Ok((command, log, (assets, store)))
}

// Only sockets cross between the launcher worker and the RPC LocalSet. If the
// caller drops its future, closing cancel_tx notifies the owner without blocking
// the executor. Dropping the JoinHandle does not cancel the owner's cleanup.
async fn session<F: Future>(
    cmd: Command,
    log: File,
    lease: impl Send + 'static,
    run: impl FnOnce(UnixStream, UnixStream) -> F,
) -> io::Result<F::Output> {
    let (ready, connected) = oneshot::channel::<(Socket, Socket)>();
    let (cancel_tx, cancelled) = oneshot::channel::<()>();
    let owner = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        // A private driver permits cleanup even if the caller's runtime stops.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                tokio::select! {
                    biased;
                    _=cancelled=>Err(io::Error::other("guest transaction cancelled")),
                    result=own(cmd,log,ready)=>result,
                }
            })
    });
    let job = async {
        let Ok((rpc, control)) = connected.await else {
            return Ok(None);
        };
        let rpc = UnixStream::from_std(rpc)?;
        let control = UnixStream::from_std(control)?;
        Ok::<_, io::Error>(Some(run(rpc, control).await))
    };
    let join = async { owner.await.map_err(io::Error::other)? };
    // A failed worker must cancel even an unresponsive callback. A finished
    // callback still needs a successful worker join before we can return.
    tokio::pin!(join, job);
    let output = tokio::select! {
        result = &mut join => {
            result?;
            job.await?
        }
        result = &mut job => {
            join.await?;
            result?
        }
    };
    drop(cancel_tx);
    output.ok_or_else(|| io::Error::other("launcher did not connect"))
}

async fn own(
    mut cmd: Command,
    log: File,
    ready: oneshot::Sender<(Socket, Socket)>,
) -> io::Result<()> {
    let (rpc, peer) = Socket::pair()?;
    rpc.set_nonblocking(true)?;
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
    let inherited = open_descriptors()?;
    // SAFETY: only async-signal-safe fcntl and close run after fork. peer stays
    // open until spawn completes. Never clear CLOEXEC in the Host.
    unsafe {
        cmd.pre_exec(move || {
            for candidate in &inherited {
                if *candidate < 3 || *candidate == fd {
                    continue;
                }
                let flags = libc::fcntl(*candidate, libc::F_GETFD);
                if flags != -1 && flags & libc::FD_CLOEXEC == 0 {
                    libc::close(*candidate);
                }
            }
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
        let (endpoint, control) = pair()?;
        control.set_nonblocking(true)?;
        ready
            .send((rpc, control))
            .map_err(|_| io::Error::other("guest owner disappeared"))?;
        relay(endpoint, commands, reader, &mut child).await
    };
    // Covers the 90 s workload, reservation, startup, private wait and shutdown.
    timeout(SESSION_LIMIT, async {
        tokio::try_join!(transaction, console(raw, log))
    })
    .await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Seek;
    use std::os::unix::fs::PermissionsExt;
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
        if s != "{\"event\":\"exited\",\"code\":0}\n" {
            return Err(io::Error::other("missing verified exit"));
        }
        Ok(())
    }
    #[tokio::test(flavor = "current_thread")]
    async fn relay_waits_and_preserves_console() -> io::Result<()> {
        let mut file = tempfile::tempfile()?;
        session(fake("0"), file.try_clone()?, (), job).await??;
        file.rewind()?;
        let mut s = String::new();
        file.read_to_string(&mut s)?;
        assert_eq!(s, "ww-exit raw\n");
        let error = session(fake("7"), tempfile::tempfile()?, (), job)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("launcher exited"));
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn relay_failure_stops_a_pending_job() -> io::Result<()> {
        let session = session(
            fake("0"),
            tempfile::tempfile()?,
            (),
            |rpc, mut control| async move {
                control.write_u8(b'X').await.unwrap();
                let _keep = (rpc, control);
                std::future::pending::<()>().await
            },
        );
        let error = timeout(Duration::from_secs(3), session).await?.unwrap_err();
        assert!(error.to_string().contains("unexpected Host command"));
        Ok(())
    }
    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_preserves_worker_progress_and_reaps() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let pidfile = dir.path().join("pid");
        let mut cmd = Command::new("/bin/bash");
        cmd.env_clear().env("PIDFILE", &pidfile).args([
            "-c",
            &format!("echo $$ > \"$PIDFILE\"\n{SCRIPT}"),
            "test",
        ]);
        // A delayed lease release models a slow filesystem after reap.
        struct SlowLease {
            _held: oneshot::Sender<()>,
        }
        impl Drop for SlowLease {
            fn drop(&mut self) {
                std::thread::sleep(Duration::from_millis(350));
            }
        }
        let (held, released) = oneshot::channel();
        let stopped = timeout(
            Duration::from_millis(500),
            session(
                cmd,
                tempfile::tempfile()?,
                SlowLease { _held: held },
                |a, b| async move {
                    let _keep = (a, b);
                    std::future::pending::<()>().await
                },
            ),
        )
        .await;
        assert!(stopped.is_err());
        let mut released = released;
        sleep(Duration::from_millis(20)).await;
        assert!(matches!(
            released.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(timeout(Duration::from_secs(3), released).await?.is_err());
        let pid = std::fs::read_to_string(pidfile)?
            .trim()
            .parse::<i32>()
            .unwrap();
        // SAFETY: signal zero tests existence only.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        Ok(())
    }

    fn store_guest(root: &std::path::Path, store: &std::path::Path, archive: [u8; 32]) -> Guest {
        Guest {
            fhs: root.into(),
            cache: root.into(),
            state: root.into(),
            store: store.into(),
            console: root.join("console.log"),
            image: format!("example.invalid/image@sha256:{}", "a".repeat(64)),
            domain: "b".repeat(64),
            inventory: [0; 32],
            supervisor: [0; 32],
            adapter: [0; 32],
            archive,
        }
    }

    #[test]
    fn store_directory_and_archive_permissions_are_verified() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let store = base.join("store");
        std::fs::create_dir(&store)?;
        std::fs::set_permissions(&store, Permissions::from_mode(0o700))?;
        let archive = b"archive";
        std::fs::write(store.join("store.tar"), archive)?;
        std::fs::set_permissions(store.join("store.tar"), Permissions::from_mode(0o400))?;
        let g = store_guest(&base, &store, Sha256::digest(archive).into());
        assert_eq!(store_archive(&g)?.1, archive.len() as u64);
        std::fs::set_permissions(&store, Permissions::from_mode(0o750))?;
        assert!(store_archive(&g).is_err());
        std::fs::set_permissions(&store, Permissions::from_mode(0o700))?;
        std::fs::set_permissions(store.join("store.tar"), Permissions::from_mode(0o600))?;
        assert!(store_archive(&g).is_err());
        std::fs::set_permissions(store.join("store.tar"), Permissions::from_mode(0o400))?;
        std::fs::write(store.join("extra"), b"x")?;
        assert!(store_archive(&g).is_err());
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn launcher_child_inherits_no_extra_descriptors() -> io::Result<()> {
        let file = tempfile::tempfile()?;
        let raw = file.as_raw_fd();
        let target = 100;
        if unsafe { libc::dup2(raw, target) } < 0 {
            return Err(io::Error::last_os_error());
        }
        drop(file);
        if unsafe { libc::fcntl(target, libc::F_SETFD, 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        struct CloseFd(i32);
        impl Drop for CloseFd {
            fn drop(&mut self) {
                unsafe {
                    libc::close(self.0);
                }
            }
        }
        let _fd = CloseFd(target);
        let script = format!(
            "if [ -e /dev/fd/$LEAK ]; then echo leak >&2; else echo clean >&2; fi\n{SCRIPT}"
        );
        let mut cmd = Command::new("/bin/bash");
        cmd.env_clear()
            .env("STATUS", "0")
            .env("LEAK", target.to_string())
            .args(["-c", &script, "test"]);
        let mut log = tempfile::tempfile()?;
        session(cmd, log.try_clone()?, (), job).await??;
        log.rewind()?;
        let mut output = String::new();
        log.read_to_string(&mut output)?;
        assert_eq!(output, "clean\nww-exit raw\n");
        Ok(())
    }
}
