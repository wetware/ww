use super::*;
use io::ErrorKind;
use tempfile::tempdir;

// Exercise delivery independently of compiler validation.
pub(super) struct Accepted(pub(super) Vec<u8>);
impl AcceptedArtifact for Accepted {
    fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

fn save(bytes: Vec<u8>, path: &Path) -> Result<(), Failure> {
    deliver(
        Ok(Accepted(bytes)),
        Destination::File(path),
        &CancellationToken::new(),
    )
}

fn unchanged(path: &Path) {
    assert_eq!(fs::read(path).unwrap(), b"old");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn failed_compile_has_no_output_or_diagnostic_on_stdout() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    let mut out = vec![];
    for destination in [
        Destination::Stdout(&mut out as &mut dyn Write),
        Destination::File(&path),
    ] {
        let result = deliver(
            Err::<Accepted, _>(anyhow::anyhow!("stage failed")),
            destination,
            &CancellationToken::new(),
        );
        assert!(matches!(result, Err(Failure::Compilation(e)) if e.to_string() == "stage failed"));
    }
    assert!(out.is_empty());
    unchanged(&path);
}

#[test]
fn length_checked_before_opening_either_destination() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    let mut out = vec![];
    for len in [0, MAX_COMPONENT_BYTES + 1] {
        for destination in [
            Destination::Stdout(&mut out as &mut dyn Write),
            Destination::File(&path),
        ] {
            let result = deliver(
                Ok(Accepted(vec![0; len])),
                destination,
                &CancellationToken::new(),
            );
            assert!(
                matches!(result, Err(Failure::Transfer(e)) if e.kind() == ErrorKind::InvalidData)
            );
        }
    }
    assert!(out.is_empty());
    unchanged(&path);
}

#[test]
fn creates_and_replaces_exact_binary_up_to_limit() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    save(vec![0xff], &path).unwrap();
    let old = fs::File::open(&path).unwrap();
    let bytes: Vec<_> = (0..=255).cycle().take(MAX_COMPONENT_BYTES).collect();
    save(bytes.clone(), &path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(old.metadata().unwrap().len(), 1);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    let mut out = vec![];
    deliver(
        Ok(Accepted(bytes.clone())),
        Destination::Stdout(&mut out),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(out, bytes);
}

#[test]
fn missing_parent_is_not_created() {
    let dir = tempdir().unwrap();
    let parent = dir.path().join("absent");
    assert!(
        matches!(save(vec![1], &parent.join("hello.wasm")), Err(Failure::Transfer(e)) if e.kind() == ErrorKind::NotFound)
    );
    assert!(!parent.exists());
}

#[cfg(unix)]
#[test]
fn refuses_read_only_and_does_not_copy_old_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    assert!(
        matches!(save(vec![1], &path), Err(Failure::Commit(e)) if e.kind() == ErrorKind::PermissionDenied)
    );
    unchanged(&path);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    save(vec![1], &path).unwrap();
    assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o177, 0);
}

#[cfg(unix)]
#[test]
fn refuses_live_and_dangling_symlinks_and_directories() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    let target = dir.path().join("target");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(matches!(save(vec![1], &path), Err(Failure::Commit(_))));
    assert!(!target.exists());
    fs::write(&target, b"old").unwrap();
    assert!(matches!(save(vec![1], &path), Err(Failure::Commit(_))));
    assert_eq!(fs::read_link(path).unwrap(), target);
    assert_eq!(fs::read(target).unwrap(), b"old");
    assert!(matches!(save(vec![1], dir.path()), Err(Failure::Commit(_))));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn failed_rename_preserves_destination() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    let staged = NamedTempFile::new_in(dir.path()).unwrap();
    fs::remove_file(staged.path()).unwrap();
    assert!(
        matches!(commit(staged, &path, &CancellationToken::new()), Err(Failure::Commit(e)) if e.kind() == ErrorKind::NotFound)
    );
    unchanged(&path);
}

#[test]
fn cancellation_before_commit_discards_staging_and_after_commit_keeps_output() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    for cancelled in [true, false] {
        let cancel = CancellationToken::new();
        let mut staged = NamedTempFile::new_in(dir.path()).unwrap();
        transfer(&mut staged, b"new", &cancel).unwrap();
        if cancelled {
            cancel.cancel();
        }
        let result = commit(staged, &path, &cancel);
        if cancelled {
            assert!(matches!(result, Err(Failure::Cancelled)));
            unchanged(&path);
        } else {
            result.unwrap();
            cancel.cancel();
            assert_eq!(fs::read(&path).unwrap(), b"new");
        }
    }
}

#[derive(Default)]
struct Sink {
    bytes: Vec<u8>,
    flushes: usize,
    fail_flush: bool,
    cancel_after_write: Option<CancellationToken>,
}

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(2);
        self.bytes.extend_from_slice(&data[..n]);
        if let Some(token) = &self.cancel_after_write {
            token.cancel();
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.fail_flush {
            return Err(ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }
}

#[test]
fn short_writes_and_failed_flush_never_repeat_bytes() {
    for fail_flush in [true, false] {
        let mut sink = Sink {
            fail_flush,
            ..Default::default()
        };
        let result = deliver(
            Ok(Accepted(vec![0, 255, 1, 0, 2])),
            Destination::Stdout(&mut sink),
            &CancellationToken::new(),
        );
        if fail_flush {
            assert!(
                matches!(result, Err(Failure::Transfer(e)) if e.kind() == ErrorKind::BrokenPipe)
            );
        } else {
            result.unwrap();
        }
        assert_eq!(sink.bytes, [0, 255, 1, 0, 2]);
        assert_eq!(sink.flushes, 1);
    }
}

#[test]
fn cancellation_and_write_zero_leave_only_delivered_prefix() {
    let cancel = CancellationToken::new();
    let mut sink = Sink {
        cancel_after_write: Some(cancel.clone()),
        ..Default::default()
    };
    assert!(matches!(
        transfer(&mut sink, b"bytes", &cancel),
        Err(Failure::Cancelled)
    ));
    assert_eq!(sink.bytes, b"by");
    assert_eq!(sink.flushes, 0);
    let mut buf = [0; 2];
    assert!(
        matches!(transfer(&mut &mut buf[..], b"bytes", &CancellationToken::new()), Err(Failure::Transfer(e)) if e.kind() == ErrorKind::WriteZero)
    );
    assert_eq!(&buf, b"by");
}

#[test]
fn bare_operand_replaces_in_current_directory() {
    let file = NamedTempFile::new_in(".").unwrap();
    let bare = Path::new(file.path().file_name().unwrap());
    save(vec![0, 0xff], bare).unwrap();
    assert_eq!(fs::read(bare).unwrap(), [0, 0xff]);
}

#[test]
fn already_cancelled_delivery_never_touches_a_destination() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut sink = Sink::default();
    for destination in [
        Destination::Stdout(&mut sink as &mut dyn Write),
        Destination::File(&path),
    ] {
        assert!(matches!(
            deliver(Ok(Accepted(vec![1])), destination, &cancel),
            Err(Failure::Cancelled)
        ));
    }
    assert!(sink.bytes.is_empty());
    assert_eq!(sink.flushes, 0);
    unchanged(&path);
}
