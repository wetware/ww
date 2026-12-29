//! Only the installed CLI opts into automatic native code reuse. Wasmtime
//! checks compatibility, so the directory must be trusted as executable code.
use anyhow::{ensure, Result};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

pub(super) fn installed_directory() -> Result<Option<PathBuf>, String> {
    select().map_err(|error| format!("{error:#}"))
}

fn select() -> Result<Option<PathBuf>> {
    let Some(home) = dirs::home_dir() else {
        return Ok(None);
    };
    let root = home.join(".ww");
    if std::env::current_exe()? != root.join("bin/ww") {
        return Ok(None);
    }
    // SAFETY: the identity queries take no pointers.
    let (uid, euid, gid, egid) = unsafe {
        (
            libc::getuid(),
            libc::geteuid(),
            libc::getgid(),
            libc::getegid(),
        )
    };
    if uid == 0 || gid == 0 || uid != euid || gid != egid || privileged()? {
        return Ok(None);
    }
    private_directory(&root, uid).map(Some)
}

#[cfg(target_os = "linux")]
fn privileged() -> Result<bool> {
    use anyhow::Context;
    // AT_SECURE covers privilege transitions on exec. Also exclude inherited
    // capabilities, including service units with ambient capabilities.
    // SAFETY: getauxval takes a numeric key.
    if unsafe { libc::getauxval(libc::AT_SECURE) } != 0 {
        return Ok(true);
    }
    let status = fs::read_to_string("/proc/self/status")?;
    let permitted = status
        .lines()
        .find_map(|s| s.strip_prefix("CapPrm:"))
        .context("missing process capability set")?;
    Ok(u64::from_str_radix(permitted.trim(), 16)? != 0)
}

#[cfg(target_os = "macos")]
fn privileged() -> Result<bool> {
    // SAFETY: issetugid takes no arguments.
    Ok(unsafe { libc::issetugid() } != 0)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn privileged() -> Result<bool> {
    Ok(true)
}

fn private_directory(root: &Path, uid: u32) -> Result<PathBuf> {
    ensure!(root.is_absolute(), "relative installation directory");
    // Walk from / down. Only root and the account may replace the next
    // component. Wasmtime will reopen paths, even from its cleanup worker.
    let mut path = PathBuf::new();
    for component in root.components() {
        ensure!(
            matches!(component, Component::RootDir | Component::Normal(_)),
            "noncanonical installation directory"
        );
        path.push(component);
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_dir() && (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0,
            "untrusted cache ancestor {}",
            path.display()
        );
        #[cfg(target_os = "macos")]
        check_acl(&path)?;
    }
    open_cache(root, uid)
}

fn require_private(path: &Path, uid: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o777 == 0o700,
        "expected private mode 0700 directory at {}",
        path.display()
    );
    Ok(())
}

fn open_cache(root: &Path, uid: u32) -> Result<PathBuf> {
    // After cache removal Wasmtime can recreate the path using the process
    // umask. Keep a second private boundary outside Wasmtime's control.
    require_private(root, uid)?;
    let path = root.join(cache::PRIVATE_WASMTIME_DIRECTORY);
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    require_private(&path, uid)?;
    #[cfg(target_os = "macos")]
    check_acl(&path)?;
    check_contents(&path, uid, 0)?;
    Ok(path)
}

// Reject pre-existing redirects and foreign files. Concurrent Wasmtime
// writers can rename scratch files and remove entries during cleanup.
fn check_contents(path: &Path, uid: u32, depth: u8) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let meta = match entry.metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        ensure!(meta.uid() == uid, "foreign Wasmtime cache entry");
        if meta.is_dir() {
            // Wasmtime stores modules/<compiler>/<key> and cleanup locks.
            ensure!(
                depth < 2 && (depth != 0 || entry.file_name() == "modules"),
                "unexpected Wasmtime cache directory"
            );
            check_contents(&entry.path(), uid, depth + 1)?;
        } else {
            ensure!(
                depth == 2 || (depth == 0 && entry.path().file_stem() == Some(".cleanup".as_ref())),
                "unexpected Wasmtime cache file"
            );
            ensure!(
                meta.is_file() && meta.nlink() == 1,
                "unexpected Wasmtime cache entry"
            );
        }
    }
    Ok(())
}

// Darwin ACLs can grant rights beyond the mode bits. Accept deny-only ACLs
// (including the standard deny-delete entry on user homes).
#[cfg(target_os = "macos")]
fn check_acl(path: &Path) -> Result<()> {
    use std::{
        ffi::{c_int, c_void, CString},
        io,
        os::unix::ffi::OsStrExt,
        ptr,
    };
    type Handle = *mut c_void;
    // Darwin <sys/acl.h>. libc does not expose these interfaces.
    unsafe extern "C" {
        fn acl_get_file(path: *const libc::c_char, kind: c_int) -> Handle;
        fn acl_get_entry(acl: Handle, index: c_int, entry: *mut Handle) -> c_int;
        fn acl_get_tag_type(entry: Handle, tag: *mut c_int) -> c_int;
        fn acl_free(acl: Handle) -> c_int;
    }
    const ACL_TYPE_EXTENDED: c_int = 0x100;
    const ACL_EXTENDED_DENY: c_int = 2;
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: name is NUL terminated. Each entry borrows the live ACL.
    // Free the ACL exactly once after iteration, including on failure.
    unsafe {
        let acl = acl_get_file(name.as_ptr(), ACL_TYPE_EXTENDED);
        if acl.is_null() {
            let error = io::Error::last_os_error();
            // Darwin also returns ENOENT for an existing path without an ACL.
            if error.kind() == io::ErrorKind::NotFound && fs::symlink_metadata(path)?.is_dir() {
                return Ok(());
            }
            return Err(error.into());
        }
        let mut entry = ptr::null_mut();
        let mut tag = 0;
        let mut index = 0; // ACL_FIRST_ENTRY
        let accepted = loop {
            if acl_get_entry(acl, index, &mut entry) != 0 {
                break io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL);
            }
            if acl_get_tag_type(entry, &mut tag) != 0 || tag != ACL_EXTENDED_DENY {
                break false;
            }
            index = -1; // ACL_NEXT_ENTRY
        };
        acl_free(acl);
        ensure!(accepted, "untrusted cache ACL on {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn private_root_rejects_replacement_and_never_repairs_permissions() {
        let home = tempfile::tempdir().unwrap();
        let uid = home.path().metadata().unwrap().uid();
        let root = home.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(open_cache(root, uid).is_err());
        assert!(!root.join(cache::PRIVATE_WASMTIME_DIRECTORY).exists());
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let path = open_cache(root, uid).unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o700);
        assert!(open_cache(root, uid.wrapping_add(1)).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(open_cache(root, uid).is_err());
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o755);
        fs::remove_dir(&path).unwrap();
        symlink(home.path(), &path).unwrap();
        assert!(open_cache(root, uid).is_err());
    }

    #[test]
    fn private_tree_rejects_redirects_and_shared_files() {
        let dir = tempfile::tempdir().unwrap();
        let uid = dir.path().metadata().unwrap().uid();
        let root = dir.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let path = open_cache(root, uid).unwrap();
        let entries = path.join("modules/engine");
        fs::create_dir_all(&entries).unwrap();
        let file = entries.join("key");
        fs::write(&file, b"opaque").unwrap();
        open_cache(root, uid).unwrap();
        let other = dir.path().join("other");
        fs::hard_link(&file, &other).unwrap();
        assert!(open_cache(root, uid).is_err());
        fs::remove_file(file).unwrap();
        symlink(other, entries.join("key")).unwrap();
        assert!(open_cache(root, uid).is_err());
    }

    #[test]
    fn shared_or_redirected_ancestor_disables_automatic_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let uid = path.metadata().unwrap().uid();
        let root = path.join(".ww");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_directory(&root, uid).is_err());
        assert!(!root.join(cache::PRIVATE_WASMTIME_DIRECTORY).exists());
    }
}
