//! Single-threaded Linux service. Youki forks from this thread.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
compile_error!("native-supervisor runtime currently supports Linux arm64 only");
mod archive;
mod container;
mod diagnostics;
mod idmap;
mod image;
mod linux;
mod managed;
mod process;
mod rpc;
mod stream;
mod userns;

use anyhow::{bail, ensure, Context, Result};
use std::path::PathBuf;

fn parse(input: impl IntoIterator<Item = String>) -> Result<rpc::ServeConfig> {
    let mut args = input.into_iter();
    ensure!(args.next().as_deref() == Some("serve"), "expected serve");
    let (mut store, mut image, mut cell, mut state) = (None, None, None, None);
    let (mut fd, mut vsock, mut base) = (None, None, None);
    let mut diagnostic_stdout = false;
    let mut store_pin = None;
    let mut poweroff = false;
    let mut seen = std::collections::HashSet::new();
    while let Some(key) = args.next() {
        ensure!(seen.insert(key.clone()), "duplicate option {key}");
        let mut value = || {
            args.next()
                .with_context(|| format!("missing value for {key}"))
        };
        match key.as_str() {
            "--diagnostic-stdout" => diagnostic_stdout = true,
            "--store" => store = Some(PathBuf::from(value()?)),
            "--store-sha256" => store_pin = Some(value()?),
            "--image" => image = Some(value()?),
            "--cell-binary" => cell = Some(PathBuf::from(value()?)),
            "--state-dir" => state = Some(PathBuf::from(value()?)),
            "--fd" => fd = Some(value()?.parse::<i32>()?),
            "--vsock-port" => vsock = Some(value()?.parse::<u32>()?),
            "--cgroup-base" => base = Some(value()?),
            "--poweroff-on-exit" => poweroff = true,
            _ => bail!("unsupported option {key}"),
        }
    }
    ensure!(
        fd.is_none() || vsock.is_none(),
        "select exactly one transport"
    );
    ensure!(
        fd.unwrap_or(3) >= 3 && !matches!(vsock, Some(0 | u32::MAX)),
        "invalid transport"
    );
    ensure!(
        (!poweroff && vsock.is_none()) || std::process::id() == 1,
        "guest options require PID 1"
    );
    Ok(rpc::ServeConfig {
        diagnostic_stdout,
        store_pin: store_pin.context("--store-sha256 required")?,
        store: store.context("--store required")?,
        image_ref: image.context("--image required")?,
        cell_binary: cell.context("--cell-binary required")?,
        state_dir: state.context("--state-dir required")?,
        fd: fd.unwrap_or(3),
        cgroup_base: base.context("--cgroup-base required")?,
        vsock_port: vsock,
        poweroff_on_exit: poweroff,
    })
}

fn main() -> Result<()> {
    rpc::run_serve(parse(std::env::args().skip(1))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_profile_requires_pin_and_delegation() {
        let args = [
            "serve",
            "--store",
            "/store",
            "--image",
            "ref",
            "--state-dir",
            "/run/ww",
            "--cell-binary",
            "/bin/native-cell",
        ];
        let launch = |extra: &[&str]| parse(args.iter().chain(extra).map(|s| s.to_string()));
        assert!(launch(&["--cgroup-base", "/delegated"]).is_err());
        assert!(launch(&["--store-sha256", "pin"]).is_err());
        let pinned = ["--store-sha256", "pin", "--cgroup-base", "/delegated"];
        assert_eq!(launch(&pinned).unwrap().fd, 3);
        for invalid in ["--direct-bootstrap", "--rootfs-mode"] {
            let mut options = pinned.to_vec();
            options.push(invalid);
            assert!(launch(&options).is_err());
        }
    }
}
