use std::io::{self, Read};

pub fn read_output(mut reader: impl Read) -> Vec<u8> {
    let mut output = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return output,
            Ok(size) => output.extend_from_slice(&buffer[..size]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            // Linux PTY masters signal slave closure with EIO instead of EOF.
            #[cfg(unix)]
            Err(err) if err.raw_os_error() == Some(libc::EIO) => return output,
            Err(err) => panic!("read probe output: {err}"),
        }
    }
}

#[cfg(unix)]
pub fn open_pty() -> (std::fs::File, std::fs::File) {
    use std::os::fd::FromRawFd;

    let mut master = -1;
    let mut slave = -1;
    // SAFETY: both output pointers are valid. Null optional arguments request
    // the platform's default terminal settings. Successful descriptors are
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
        // SAFETY: openpty returned valid descriptors. Prevent other concurrently
        // spawned probes from retaining this terminal after its child exits.
        let result = unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) };
        assert_eq!(
            result,
            0,
            "set PTY close-on-exec: {}",
            io::Error::last_os_error()
        );
    }
    // SAFETY: openpty succeeded and returned two distinct, owned descriptors.
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    }
}
