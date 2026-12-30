//! Ordinary Linux launcher for a single private supervisor session.
//!
//! The Host supplies trusted paths and starts inside an existing delegated
//! cgroup. The supervisor checks the controllers. The Host must compare
//! `image()` with the authorized image and adapter pins before spawning.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Operator-owned configuration. Never populate paths from a workload.
#[derive(Debug, Clone)]
pub struct Config {
    pub supervisor: PathBuf,
    pub cell_binary: PathBuf,
    pub store: PathBuf,
    /// Fresh, empty, private directory owned by the launching user.
    pub state_dir: PathBuf,
    /// Exact repository and digest from the authorized configuration.
    pub image: String,
    /// Absolute path relative to the unified cgroup mount.
    pub cgroup_base: String,
}

impl Config {
    fn command(&self) -> io::Result<Command> {
        for path in [
            &self.supervisor,
            &self.cell_binary,
            &self.store,
            &self.state_dir,
        ] {
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected absolute launcher paths",
                ));
            }
        }
        let state = fs::symlink_metadata(&self.state_dir)?;
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        if !state.is_dir()
            || state.uid() != uid
            || state.mode() & 0o777 != 0o700
            || fs::read_dir(&self.state_dir)?.next().transpose()?.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "expected an empty private state directory (0700)",
            ));
        }

        let mut command = Command::new(&self.supervisor);
        command
            .arg("serve")
            .arg("--store")
            .arg(&self.store)
            .arg("--image")
            .arg(&self.image)
            .arg("--cell-binary")
            .arg(&self.cell_binary)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--cgroup-base")
            .arg(&self.cgroup_base)
            .args(["--fd", "3"]);
        Ok(command)
    }
}

/// Keep the handle on a blocking worker from launch through reap. Only the
/// stream and a stop signal cross the async boundary. Treat sender loss as
/// a stop request. Call `shutdown` and check the exit status. Dropping this
/// handle also waits for cleanup and cannot report errors.
#[must_use]
pub struct Supervisor {
    child: Child,
    stream: Option<UnixStream>,
}

impl Supervisor {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Transfer the only Host endpoint. Closing it signals disconnect even
    /// if the Host retains this handle to observe termination.
    pub fn take_stream(&mut self) -> io::Result<UnixStream> {
        self.stream.take().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "supervisor stream already taken",
            )
        })
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Request shutdown and reap. An error or unsuccessful status requires
    /// independent cleanup verification before releasing any storage lease.
    pub fn shutdown(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        if self.stream.take().is_none() {
            // SAFETY: this handle owns the unreaped child exclusively.
            if unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) } < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ESRCH) {
                    return Err(err);
                }
            }
        }
        // Allow the supervisor's 10-second teardown deadline to expire first.
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                self.child.kill()?;
                self.child.wait()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "forced supervisor exit, Cell cleanup unverified",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn spawn(mut command: Command, diagnostics: Option<UnixDatagram>) -> io::Result<Supervisor> {
    let output = if let Some(socket) = diagnostics {
        command.arg("--diagnostic-stdout");
        Stdio::from(OwnedFd::from(socket))
    } else {
        Stdio::null()
    };
    let (stream, peer) = UnixStream::pair()?;
    // Keep the source above stdio and the bootstrap slot even when the
    // launcher started with standard descriptors closed.
    // SAFETY: peer owns a live fd and fcntl returns a new descriptor.
    let fd = unsafe { libc::fcntl(peer.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 4) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ownership of the successful duplicate transfers exactly once.
    let child_socket = unsafe { OwnedFd::from_raw_fd(fd) };
    command
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(Stdio::null());
    // SAFETY: after fork use only dup2 and the Linux close_range syscall.
    // CLOEXEC leaves Rust's exec-error pipe usable until a successful exec.
    // The closure owns child_socket and the parent drops it after spawn.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(child_socket.as_raw_fd(), 3) < 0
                || libc::syscall(
                    libc::SYS_close_range,
                    4u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok(Supervisor {
        child,
        stream: Some(stream),
    })
}

/// Enter a delegated outer user namespace before the supervisor mounts
/// anything. util-linux and the system mapping helpers enforce the account's
/// subordinate ranges. The operator supplies a separate approved archive pin.
pub fn launch_prepared(config: &Config, store_sha256: &str) -> io::Result<Supervisor> {
    spawn(prepared_command(config, store_sha256)?, None)
}

/// As launch_prepared, with a private termination record sink.
pub fn launch_prepared_observed(
    config: &Config,
    store_sha256: &str,
    diagnostics: UnixDatagram,
) -> io::Result<Supervisor> {
    spawn(prepared_command(config, store_sha256)?, Some(diagnostics))
}

fn prepared_command(config: &Config, store_sha256: &str) -> io::Result<Command> {
    let serve = config.command()?;
    // SAFETY: geteuid has no arguments.
    if unsafe { libc::geteuid() } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "requires ordinary unprivileged launcher",
        ));
    }
    for helper in ["/usr/bin/newuidmap", "/usr/bin/newgidmap"] {
        if !std::path::Path::new(helper).is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing {helper} for delegated IDs"),
            ));
        }
    }
    let mut command = Command::new("/usr/bin/unshare");
    command
        .args(["--user", "--map-auto", "--map-root-user", "--"])
        .arg(serve.get_program())
        .args(serve.get_args())
        .arg("--store-sha256")
        .arg(store_sha256);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn only_bootstrap_survives_exec_and_disconnect_reaches_child() -> io::Result<()> {
        let mut probe = Command::new("/bin/sh");
        probe.env("WW_TEST_PROVIDER", "sentinel").args([
            "-c",
            r#"
            test -z "${WW_TEST_PROVIDER+x}" || exit 1
            test ! -e /proc/self/fd/40 || exit 2
            printf ready >&3
            if read -r line <&3; then exit 3; fi
            exit 23
        "#,
        ]);
        // SAFETY: dup2 only runs in the child. Create a non-CLOEXEC
        // descriptor as a positive control for the launcher's close_range.
        unsafe {
            probe.pre_exec(|| {
                if libc::dup2(0, 40) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut session = spawn(probe, None)?;
        let mut stream = session.take_stream()?;
        assert!(session.take_stream().is_err());
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut buf = [0; 5];
        stream.read_exact(&mut buf)?;
        assert_eq!(&buf, b"ready");
        drop(stream);
        let deadline = Instant::now() + Duration::from_secs(3);
        while session.try_wait()?.is_none() {
            assert!(Instant::now() < deadline, "child missed disconnect");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(session.shutdown()?.code(), Some(23));
        Ok(())
    }

    #[test]
    fn missing_executable_reports_exec_error() {
        let result = spawn(Command::new("/dev/null/missing"), None);
        assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::ENOTDIR));
    }
}
