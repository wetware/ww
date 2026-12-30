//! Private, best-effort termination evidence. No command, environment, paths
//! or stream contents. A request or counter increment cannot identify a killer.
use serde::Serialize;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Instant;

#[derive(Clone, Copy, Serialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Deadline,
    Explicit,
    LastOwner,
    StartupFailure,
    StartupCancelled,
    Disconnect,
    Shutdown,
}

#[derive(Serialize, Debug)]
pub struct Kill {
    pub cgroup_errno: Option<i32>,
    pub fallback_ok: Option<bool>,
    pub ok: bool,
}

#[derive(Serialize)]
struct Attempt {
    trigger: Trigger,
    at_us: u64,
    result: Kill,
}

#[derive(Serialize)]
struct Snapshot {
    events: Option<String>,
    events_local: Option<String>,
    peak: Option<u64>,
    max: Option<String>,
    cpu: Option<String>,
    pids: Option<String>,
}

impl Snapshot {
    fn read(path: &Path) -> Self {
        let read = |key| {
            fs::read_to_string(path.join(key))
                .ok()
                .filter(|s| s.len() <= 384)
                .map(|s| s.trim().to_owned())
        };
        Self {
            events: read("memory.events"),
            events_local: read("memory.events.local"),
            peak: read("memory.peak").and_then(|n| n.parse().ok()),
            max: read("memory.max"),
            cpu: read("cpu.stat"),
            pids: read("pids.events"),
        }
    }
}

#[derive(Serialize)]
struct Exit {
    at_us: u64,
    raw: i32,
    code: Option<i32>,
    signal: Option<i32>,
}

#[derive(Serialize)]
pub struct Trace {
    #[serde(skip)]
    armed: Instant,
    armed_monotonic_us: Option<u64>,
    wall_ms: u64,
    admission: Snapshot,
    selected: Option<&'static str>,
    selected_us: Option<u64>,
    deadline_fired_us: Option<u64>,
    first_kill: Option<Attempt>,
    after_reap: Option<Attempt>,
    kill_count: u64,
    cleanup_kill: Option<(u64, Kill)>,
    exit: Option<Exit>,
}

impl Trace {
    pub fn new(armed: Instant, wall_ms: u64, group: &Path) -> Self {
        Self {
            armed,
            armed_monotonic_us: monotonic_us(),
            wall_ms,
            admission: Snapshot::read(group),
            selected: None,
            selected_us: None,
            deadline_fired_us: None,
            first_kill: None,
            after_reap: None,
            kill_count: 0,
            cleanup_kill: None,
            exit: None,
        }
    }

    pub fn now(&self) -> u64 {
        self.armed.elapsed().as_micros() as u64
    }

    pub fn selected(&mut self, branch: &'static str) {
        self.selected = Some(branch);
        self.selected_us = Some(self.now());
        if branch == "deadline" {
            self.deadline_fired_us = self.selected_us;
        }
    }

    pub fn exit(&mut self, raw: i32) {
        self.exit = Some(Exit {
            at_us: self.now(),
            raw,
            code: libc::WIFEXITED(raw).then(|| libc::WEXITSTATUS(raw)),
            signal: libc::WIFSIGNALED(raw).then(|| libc::WTERMSIG(raw)),
        });
    }

    pub fn kill(&mut self, trigger: Option<Trigger>, at_us: u64, result: Kill) {
        if let Some(trigger) = trigger {
            self.kill_count = self.kill_count.saturating_add(1);
            let slot = if self.exit.is_some() {
                &mut self.after_reap
            } else {
                &mut self.first_kill
            };
            slot.get_or_insert(Attempt {
                trigger,
                at_us,
                result,
            });
        } else {
            self.cleanup_kill = Some((at_us, result));
        }
    }

    pub fn report(&self, id: &str, pid: i32, group: &Path) -> Vec<u8> {
        let record = serde_json::json!({
            "version": 1, "instance": id, "pid": pid,
            "trace": self, "before_delete": Snapshot::read(group),
            "before_delete_us": self.now(),
        });
        serde_json::to_vec(&record).unwrap_or_default()
    }
}

fn monotonic_us() -> Option<u64> {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: t is writable for the duration of clock_gettime.
    (unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) } == 0)
        .then(|| t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000)
}

#[derive(Clone, Copy)]
pub enum Sink {
    Disabled,
    Datagram,
    Guest,
}

impl Sink {
    pub fn emit(self, bytes: &[u8]) {
        if bytes.is_empty() || bytes.len() > 4096 {
            return;
        }
        match self {
            Self::Disabled => {}
            Self::Datagram => {
                // SAFETY: one bounded nonblocking attempt on the launcher's
                // private datagram socket. Never block teardown on a reader.
                unsafe {
                    libc::send(
                        1,
                        bytes.as_ptr().cast(),
                        bytes.len(),
                        libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                    );
                }
            }
            Self::Guest => {
                if let Ok(mut console) = File::options()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
                    .open("/dev/console")
                {
                    let _ = console.write(&[b"ww-exit ".as_slice(), bytes, b"\n"].concat());
                }
            }
        }
    }
}
