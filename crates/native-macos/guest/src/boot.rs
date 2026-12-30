use std::ffi::CStr;
use std::fs;
use std::io::{self, Error};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::ptr;

fn check(rc: libc::c_int) -> io::Result<()> {
    if rc == -1 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

fn switch_root() -> io::Result<()> {
    // initramfs rootfs cannot be pivoted by libcontainer. Move a real tmpfs
    // mount over it, then drop references to the original root.
    fs::create_dir("/newroot")?;
    unsafe {
        check(libc::mount(
            c"tmpfs".as_ptr(),
            c"/newroot".as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            c"mode=0755,size=64m".as_ptr().cast(),
        ))?;
    }
    std::env::set_current_dir("/newroot")?;
    fs::create_dir("bin")?;
    for name in ["bin/ww-native-supervisor", "bin/native-cell"] {
        let src = format!("/{name}");
        fs::copy(&src, name)?;
        fs::remove_file(src)?;
    }
    fs::remove_file("/init")?;
    unsafe {
        check(libc::mount(
            c".".as_ptr(),
            c"/".as_ptr(),
            ptr::null(),
            libc::MS_MOVE,
            ptr::null(),
        ))?;
        check(libc::chroot(c".".as_ptr()))?;
    }
    std::env::set_current_dir("/")
}

fn mount(source: &CStr, target: &CStr, kind: &CStr, flags: libc::c_ulong) -> io::Result<()> {
    unsafe {
        check(libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags,
            ptr::null(),
        ))
    }
}

pub fn start() -> io::Result<()> {
    switch_root()?;
    fs::create_dir("/proc")?;
    let restricted = libc::MS_NODEV | libc::MS_NOSUID;
    mount(c"proc", c"/proc", c"proc", restricted | libc::MS_NOEXEC)?;
    let cmdline = fs::read_to_string("/proc/cmdline")?;
    let (image, epoch) = super::parameters(&cmdline)
        .ok_or_else(|| Error::other("missing or invalid ww.image or ww.epoch"))?;
    let now = libc::timespec {
        tv_sec: epoch,
        tv_nsec: 0,
    };
    unsafe {
        check(libc::clock_settime(libc::CLOCK_REALTIME, &now))?;
    }
    fs::create_dir("/store")?;
    mount(
        c"store",
        c"/store",
        c"virtiofs",
        restricted | libc::MS_RDONLY,
    )?;
    #[cfg(feature = "observe")]
    super::observe::spawn()?;

    eprintln!("ww-init: switching to supervisor pid=1");
    Err(Command::new("/bin/ww-native-supervisor")
        .env_clear()
        .args([
            "serve",
            "--store",
            "/store",
            "--store-sha256",
            env!("STORE_PIN"),
            "--image",
            image,
            "--cell-binary",
            "/bin/native-cell",
            "--state-dir",
            "/run/ww-native",
            "--cgroup-base",
            "/",
            "--vsock-port",
            "1024",
            "--poweroff-on-exit",
        ])
        .exec())
}
