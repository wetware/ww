//! Private, best-effort termination evidence. No command, environment, paths
//! or stream contents. A request or counter increment cannot identify a killer.
use serde::Serialize;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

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

    pub fn report(&self, id: &str, pid: i32, group: &Path) -> serde_json::Value {
        serde_json::json!({
            "version": 1, "instance": id, "pid": pid,
            "trace": self, "before_delete": Snapshot::read(group),
            "before_delete_us": self.now(),
        })
    }
}

const MAX_RECORD: usize = 4096;
const DELIVERY_BUDGET: Duration = Duration::from_millis(25);

// Keep status and request ordering even if new kernel counters grow beyond
// the private record limit. Omit whole fields, never truncate JSON or infer zero.
fn encode(mut record: serde_json::Value, verified: bool) -> Option<Vec<u8>> {
    record["cleanup_verified"] = verified.into();
    let mut bytes = serde_json::to_vec(&record).ok()?;
    for field in ["cpu", "pids", "events", "events_local"] {
        if bytes.len() <= MAX_RECORD {
            return Some(bytes);
        }
        record["counters_omitted"] = true.into();
        record["trace"]["admission"][field] = serde_json::Value::Null;
        record["before_delete"][field] = serde_json::Value::Null;
        bytes = serde_json::to_vec(&record).ok()?;
    }
    (bytes.len() <= MAX_RECORD).then_some(bytes)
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

// A short console write commits its prefix. Never repeat the entire line.
// The writer must be nonblocking. Yield on backpressure so signals and
// other RPCs can run. No acknowledgement or flush is required from a reader.
async fn write_line(writer: &mut impl Write, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

impl Sink {
    pub async fn emit(self, record: serde_json::Value, verified: bool) {
        let Some(bytes) = encode(record, verified) else {
            return;
        };
        match self {
            Self::Disabled => {}
            Self::Datagram => {
                // SAFETY: fd 1 is the launcher's connected datagram socket.
                // Send a complete record or none. Never wait for the consumer.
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
                    let line = [b"ww-exit ".as_slice(), &bytes, b"\n"].concat();
                    let _ = tokio::time::timeout(DELIVERY_BUDGET, write_line(&mut console, &line))
                        .await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Console {
        bytes: Vec<u8>,
        calls: usize,
        stalled: bool,
    }

    impl Write for Console {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.stalled || self.calls == 2 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if self.calls == 3 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = data.len().min(7);
            self.bytes.extend_from_slice(&data[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("must not wait for console drain")
        }
    }

    #[tokio::test]
    async fn partial_writes_resume_without_duplicate_prefix_or_unbounded_wait() {
        let mut console = Console {
            bytes: Vec::new(),
            calls: 0,
            stalled: false,
        };
        let line = b"ww-exit {\"version\":1}\n";
        write_line(&mut console, line).await.unwrap();
        assert_eq!(console.bytes, line);
        console.stalled = true;
        assert!(
            tokio::time::timeout(DELIVERY_BUDGET, write_line(&mut console, line))
                .await
                .is_err()
        );
        assert_eq!(console.bytes, line);
    }

    #[test]
    fn oversized_counters_preserve_raw_exit_and_cleanup_uncertainty() {
        let mut record = serde_json::json!({
            "trace": {"exit": {"raw": 9}, "admission": {}},
            "before_delete": {"events_local": "oom_kill 1"},
        });
        record["before_delete"]["cpu"] = "x".repeat(MAX_RECORD).into();
        let data = encode(record, false).unwrap();
        assert!(data.len() <= MAX_RECORD);
        let event: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(event["trace"]["exit"]["raw"], 9);
        assert_eq!(event["cleanup_verified"], false);
        assert_eq!(event["counters_omitted"], true);
        assert!(event["before_delete"]["cpu"].is_null());
        assert_eq!(event["before_delete"]["events_local"], "oom_kill 1");
    }
}
