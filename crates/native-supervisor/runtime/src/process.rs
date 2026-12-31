//! Process capability state, reaping, cleanup and `system::Process` server.

use crate::container::ContainerHandle;
use crate::diagnostics::{Sink, Trace, Trigger};
use capnp::capability::Promise;
use native_runtime::system_capnp;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::{watch, Notify};

pub type PidRegistry = Rc<RefCell<HashMap<i32, Rc<ProcessShared>>>>;
pub type ProcessRegistry = Rc<RefCell<HashMap<String, Rc<ProcessShared>>>>;

type Completion = Option<Result<i32, String>>;

pub struct ProcessShared {
    pub instance_id_hex: String,
    pub container_id: String,
    pub pid: i32,
    container: RefCell<Option<ContainerHandle>>,
    exit_tx: watch::Sender<Option<i32>>,
    kill_flag: Cell<Option<Trigger>>,
    trace: RefCell<Option<Trace>>,
    sink: Sink,
    kill_notify: Notify,
    deadline: tokio::time::Instant,
    finish_tx: Cell<Option<watch::Sender<Completion>>>,
    pub finish_rx: watch::Receiver<Option<Result<i32, String>>>,
}

impl ProcessShared {
    pub fn new(
        instance_id_hex: String,
        container: ContainerHandle,
        wall_millis: u64,
        sink: Sink,
    ) -> Rc<Self> {
        let pid = container.pid();
        let container_id = container.id().to_string();
        let (exit_tx, _) = watch::channel(None);
        let (finish_tx, finish_rx) = watch::channel(None);
        let armed = tokio::time::Instant::now();
        let trace = (!matches!(sink, Sink::Disabled))
            .then(|| Trace::new(armed.into_std(), wall_millis, container.cgroup()));
        Rc::new(Self {
            trace: RefCell::new(trace),
            sink,
            instance_id_hex,
            container: RefCell::new(Some(container)),
            container_id,
            pid,
            exit_tx,
            kill_flag: Cell::new(None),
            kill_notify: Notify::new(),
            deadline: armed + Duration::from_millis(wall_millis),
            finish_tx: Cell::new(Some(finish_tx)),
            finish_rx,
        })
    }

    pub fn exited_code(&self) -> Option<i32> {
        *self.exit_tx.borrow()
    }

    pub fn kill_requested(&self) -> bool {
        self.kill_flag.get().is_some()
    }

    pub fn record_exit(&self, status: i32) {
        if self.exit_tx.borrow().is_none() {
            if let Some(trace) = self.trace.borrow_mut().as_mut() {
                trace.exit(status);
            }
            self.exit_tx.send_replace(Some(decode_wait_status(status)));
        }
    }

    pub fn start(&self) -> anyhow::Result<()> {
        let mut guard = self.container.borrow_mut();
        let handle = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("container handle missing before start"))?;
        handle.start()
    }

    pub fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    fn kill_container(&self, trigger: Option<Trigger>) -> anyhow::Result<()> {
        if let Some(handle) = self.container.borrow_mut().as_mut() {
            let mut trace = self.trace.borrow_mut();
            let at = trace.as_ref().map_or(0, Trace::now);
            let (outcome, result) = handle.kill_all();
            if let Some(trace) = trace.as_mut() {
                trace.kill(trigger, at, outcome);
            }
            result?;
        }
        Ok(())
    }

    fn try_request_kill(&self, trigger: Trigger) -> anyhow::Result<()> {
        if !self.kill_requested() {
            self.kill_flag.set(Some(trigger));
        }
        self.kill_notify.notify_one();
        self.kill_container(Some(trigger))
    }

    pub fn request_kill(&self, trigger: Trigger) {
        if let Err(err) = self.try_request_kill(trigger) {
            eprintln!("{}: termination request failed: {err:#}", self.container_id);
        }
    }

    async fn drain(&self) -> anyhow::Result<()> {
        loop {
            let empty = self
                .container
                .borrow()
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("lost container before cgroup drain"))?
                .empty()?;
            if empty {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn observe_termination(&self) -> anyhow::Result<i32> {
        let mut exit_rx = self.exit_tx.subscribe();
        let branch = if self.exited_code().is_some() {
            "already_reaped"
        } else if self.kill_requested() {
            "already_requested"
        } else {
            tokio::select! {
                changed = exit_rx.changed() => { changed?; "reaped" }
                _ = self.kill_notify.notified() => "requested",
                _ = tokio::time::sleep_until(self.deadline) => "deadline",
            }
        };
        if let Some(trace) = self.trace.borrow_mut().as_mut() {
            trace.selected(branch);
        }
        let cleanup_by = tokio::time::Instant::now() + Duration::from_secs(8);
        if self.exited_code().is_none() {
            self.kill_container(Some(self.kill_flag.get().unwrap_or(Trigger::Deadline)))?;
            tokio::time::timeout_at(cleanup_by, exit_rx.changed())
                .await
                .map_err(|_| anyhow::anyhow!("timed out reaping container init"))??;
        }
        let code = self
            .exited_code()
            .ok_or_else(|| anyhow::anyhow!("missing init exit status"))?;
        self.kill_container(None)?;
        tokio::time::timeout_at(cleanup_by, self.drain())
            .await
            .map_err(|_| anyhow::anyhow!("timed out draining container cgroup"))??;
        Ok(code)
    }

    pub fn delete(&self) -> anyhow::Result<()> {
        let mut guard = self.container.borrow_mut();
        if let Some(handle) = guard.as_mut() {
            handle.delete()?;
        }
        *guard = None;
        Ok(())
    }
}

fn decode_wait_status(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        -1
    }
}

fn reap_available(pids: &PidRegistry) {
    loop {
        let mut status = 0i32;
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid > 0 {
            let shared = pids.borrow_mut().remove(&pid);
            if let Some(shared) = shared {
                shared.record_exit(status);
            }
        } else if pid == 0 {
            break;
        } else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
    }
}

/// Reap container init children and (when the supervisor is PID 1) orphaned
/// descendants. Single-threaded polling avoids blocking the RPC reactor.
pub fn spawn_reaper(pids: PidRegistry) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_local(async move {
        loop {
            reap_available(&pids);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
}

pub fn spawn_cleanup(shared: Rc<ProcessShared>, processes: ProcessRegistry) {
    // The task exclusively owns completion. If it is aborted, all waiters
    // see channel closure even when the owner still holds the Process.
    let finish_tx = shared
        .finish_tx
        .take()
        .expect("only one cleanup task per Process");
    tokio::task::spawn_local(async move {
        let exit = shared.observe_termination().await;
        let report =
            shared.trace.borrow_mut().take().and_then(|trace| {
                shared.container.borrow().as_ref().map(|handle| {
                    trace.report(&shared.instance_id_hex, shared.pid, handle.cgroup())
                })
            });
        // Attempt removal even after a timeout. Preserve the uncertainty if
        // final state happens to disappear after a failed observation.
        let result = match (exit, shared.delete()) {
            (Ok(code), Ok(())) => Ok(code),
            (Err(err), Ok(())) => Err(format!("termination verification failed: {err:#}")),
            (Ok(_), Err(err)) => Err(format!("cleanup failed: {err:#}")),
            (Err(exit), Err(err)) => Err(format!("termination: {exit:#}, cleanup: {err:#}")),
        };
        // Keep the reservation through the bounded diagnostic attempt.
        // Its outcome cannot turn failed cleanup into a successful wait.
        if let Some(record) = report {
            shared.sink.emit(record, result.is_ok()).await;
        }
        // Only waitpid removes a PID from the reaper registry. A failed
        // drain or delete must not orphan a still-unobserved init.
        // Retain a failed session so later spawns are refused and shutdown
        // cannot report success after an earlier unverified teardown.
        if result.is_ok() {
            processes.borrow_mut().remove(&shared.instance_id_hex);
        }
        finish_tx.send_replace(Some(result));
    });
}

pub struct ProcessImpl {
    stdin: system_capnp::byte_stream::Client,
    stdout: system_capnp::byte_stream::Client,
    stderr: system_capnp::byte_stream::Client,
    shared: Rc<ProcessShared>,
}

impl ProcessImpl {
    pub fn new(
        stdin: system_capnp::byte_stream::Client,
        stdout: system_capnp::byte_stream::Client,
        stderr: system_capnp::byte_stream::Client,
        shared: Rc<ProcessShared>,
    ) -> Self {
        Self {
            stdin,
            stdout,
            stderr,
            shared,
        }
    }
}

impl Drop for ProcessImpl {
    fn drop(&mut self) {
        self.shared.request_kill(Trigger::LastOwner);
    }
}

async fn observe_cleanup(mut rx: watch::Receiver<Completion>) -> Result<i32, capnp::Error> {
    loop {
        if let Some(result) = rx.borrow().clone() {
            return result.map_err(capnp::Error::failed);
        }
        rx.changed().await.map_err(|_| {
            capnp::Error::failed("backend lifecycle owner lost before cleanup completed".into())
        })?;
    }
}

impl system_capnp::process::Server for ProcessImpl {
    fn stdin(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::process::StdinParams,
        mut results: system_capnp::process::StdinResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        results.get().set_stream(self.stdin.clone());
        Promise::ok(())
    }

    fn stdout(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::process::StdoutParams,
        mut results: system_capnp::process::StdoutResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        results.get().set_stream(self.stdout.clone());
        Promise::ok(())
    }

    fn stderr(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::process::StderrParams,
        mut results: system_capnp::process::StderrResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        results.get().set_stream(self.stderr.clone());
        Promise::ok(())
    }

    fn wait(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::process::WaitParams,
        mut results: system_capnp::process::WaitResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        // Clone only the completion observer. The wait future must not retain
        // owning Process references.
        let finish_rx = self.shared.finish_rx.clone();
        Promise::from_future(async move {
            let code = observe_cleanup(finish_rx).await?;
            results.get().set_exit_code(code);
            Ok(())
        })
    }

    fn bootstrap(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::process::BootstrapParams,
        _results: system_capnp::process::BootstrapResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        Promise::err(capnp::Error::failed(
            "process did not export a bootstrap capability".into(),
        ))
    }

    fn kill(
        self: capnp::capability::Rc<Self>,
        _params: system_capnp::process::KillParams,
        _results: system_capnp::process::KillResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        match self.shared.try_request_kill(Trigger::Explicit) {
            Ok(()) => Promise::ok(()),
            Err(err) => Promise::err(capnp::Error::failed(format!("kill rejected: {err:#}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_and_other_observers_do_not_consume_exit() {
        let (tx, rx) = watch::channel(None);
        let mut cancelled = Box::pin(observe_cleanup(rx.clone()));
        tokio::select! {
            biased;
            _ = &mut cancelled => panic!("cleanup has not completed"),
            _ = tokio::task::yield_now() => {}
        }
        drop(cancelled);
        let (first, second, _) = tokio::join!(
            observe_cleanup(rx.clone()),
            observe_cleanup(rx.clone()),
            async {
                tx.send_replace(Some(Ok(23)));
            },
        );
        assert_eq!(first.unwrap(), 23);
        assert_eq!(second.unwrap(), 23);
        drop(tx);
        assert_eq!(observe_cleanup(rx).await.unwrap(), 23);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn lost_owner_and_failed_cleanup_never_return_exit_codes() {
        let (tx, rx) = watch::channel(None);
        drop(tx);
        assert!(observe_cleanup(rx).await.is_err());
        let (_tx, rx) = watch::channel(Some(Err("busy mount".into())));
        assert!(observe_cleanup(rx.clone()).await.is_err());
        assert!(observe_cleanup(rx).await.is_err());
    }
}
