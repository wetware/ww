//! Test only. Sample PID 1's view, including its private mount namespace.
use std::{fs, io, thread, time::Duration};

fn snapshot() -> io::Result<[usize; 4]> {
    let mut processes = 0;
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == 1 || pid == std::process::id() {
            continue;
        }
        // Field 9 follows the parenthesized comm and six other fields.
        // Count zombies too. A concurrent exit invalidates this sample.
        let stat = fs::read(entry.path().join("stat"))?;
        let flags = stat
            .rsplit(|b| *b == b')')
            .next()
            .and_then(|tail| tail.utf8_chunks().next())
            .and_then(|chunk| chunk.valid().split_ascii_whitespace().nth(6))
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or_else(|| io::Error::other("invalid proc stat"))?;
        const PF_KTHREAD: u32 = 0x0020_0000;
        if flags & PF_KTHREAD == 0 {
            processes += 1;
        }
    }

    let mut cgroups = 0;
    for entry in fs::read_dir("/proc/1/root/sys/fs/cgroup")? {
        if entry?.file_type()?.is_dir() {
            cgroups += 1;
        }
    }
    let mounts = fs::read_to_string("/proc/1/mountinfo")?
        .lines()
        .filter(|s| s.contains(" - overlay ") || s.contains("/run/ww-native/overlays/"))
        .count();
    let mut state = 0;
    // PID 1 removes the empty subdirectories during shutdown. Require the
    // parent to remain readable. A concurrent removal invalidates one sample.
    for dir in fs::read_dir("/proc/1/root/run/ww-native")? {
        let dir = dir?;
        if !matches!(
            dir.file_name().to_str(),
            Some("containers" | "bundles" | "overlays")
        ) {
            continue;
        }
        for entry in fs::read_dir(dir.path())? {
            entry?;
            state += 1;
        }
    }
    Ok([processes, cgroups, mounts, state])
}

// Inspect links only. Never duplicate PID 1's descriptors or extend socket lifetimes.
#[cfg(feature = "observe-fds")]
fn sockets() -> io::Result<Vec<(u32, u64)>> {
    let mut ids = Vec::new();
    for fd in fs::read_dir("/proc/1/fd")? {
        let fd = fd?;
        let link = fs::read_link(fd.path())?;
        let Some(id) = link
            .to_str()
            .and_then(|s| s.strip_prefix("socket:["))
            .and_then(|s| s.strip_suffix(']'))
        else {
            continue;
        };
        let number = fd
            .file_name()
            .to_string_lossy()
            .parse::<u32>()
            .map_err(|_| io::Error::other("fd"))?;
        ids.push((number, id.parse().map_err(|_| io::Error::other("inode"))?));
    }
    ids.sort_unstable();
    Ok(ids)
}

pub fn spawn() -> io::Result<()> {
    // Stage zero is single-threaded. This child inherits only the console.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        0 => {
            let mut last = None;
            #[cfg(feature = "observe-fds")]
            let mut last_ids = None;
            #[cfg(feature = "observe-fds")]
            let mut stable = 0u32;
            #[cfg(feature = "observe-fds")]
            let start = std::time::Instant::now();
            loop {
                if let Ok(sample) = snapshot() {
                    if last != Some(sample) {
                        let [processes, cgroups, mounts, state] = sample;
                        eprintln!("ww-observe processes={processes} cgroups={cgroups} mounts={mounts} state={state}");
                        last = Some(sample);
                    }
                }
                #[cfg(feature = "observe-fds")]
                if let Ok(ids) = sockets() {
                    let changed = last_ids.as_ref() != Some(&ids);
                    if changed {
                        stable = 0;
                    } else {
                        stable = stable.saturating_add(1);
                    }
                    if changed || stable == 5 || stable == 30 {
                        eprintln!(
                            "ww-fds us={} stable={stable} sockets={ids:?}",
                            start.elapsed().as_micros()
                        );
                    }
                    last_ids = Some(ids);
                } else {
                    stable = 0;
                }
                thread::sleep(Duration::from_micros(if cfg!(feature = "observe-fds") {
                    500
                } else {
                    1000
                }));
            }
        }
        _ => Ok(()),
    }
}
