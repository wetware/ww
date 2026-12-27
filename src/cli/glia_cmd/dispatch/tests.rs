use super::*;
use authority::{Epoch, EpochGuard, TerminalServer};
use clap::{Args, Command, FromArgMatches};
use std::fs;
use std::future::{pending, ready};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::tempdir;
use tokio::sync::oneshot;

fn args(operands: &[&str]) -> CompileArgs {
    let matches = CompileArgs::augment_args(Command::new("compile"))
        .try_get_matches_from(std::iter::once("compile").chain(operands.iter().copied()))
        .unwrap();
    CompileArgs::from_arg_matches(&matches).unwrap()
}

// Test the consumer with a single-use handoff. No tool or launch authority.
struct Artifact(Arc<AtomicUsize>);
impl AcceptedArtifact for Artifact {
    fn into_bytes(self) -> Vec<u8> {
        self.0.fetch_add(1, Ordering::SeqCst);
        vec![0, 255, 1]
    }
}

fn report(result: Result<Artifact>) -> Report<Artifact> {
    Report {
        result,
        diagnostics: vec![],
        truncated: false,
        stage: "driver",
        exit: Some(0),
        cleanup: Cleanup::Confirmed,
    }
}

#[tokio::test]
async fn source_never_reinterprets_wat() {
    let error = source::<Artifact>(
        LocalHost::default(),
        args(&["--from-wat"]),
        async |_, _, _| panic!("dispatched WAT"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("WAT"));
}

#[tokio::test]
async fn wat_dispatch_requires_from_wat_flag() {
    let error = wat::<Artifact>(
        LocalHost::default(),
        args(&["hello.glia"]),
        async |_, _, _| panic!("dispatched source through WAT"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("requires --from-wat"));
}

#[tokio::test]
async fn file_commit_consumes_once_and_separates_opaque_diagnostics() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.wasm");
    fs::write(&path, b"old").unwrap();
    let stdout = tempfile::NamedTempFile::new().unwrap();
    let stderr = tempfile::NamedTempFile::new().unwrap();
    let consumed = Arc::new(AtomicUsize::new(0));
    let mut accepted = report(Ok(Artifact(consumed.clone())));
    accepted.diagnostics = vec![255, 0, 10];
    accepted.truncated = true;
    finish(
        &args(&["hello.glia", "-o", path.to_str().unwrap()]),
        accepted,
        stdout.as_file(),
        stderr.as_file(),
        std::pin::pin!(pending()),
    )
    .await
    .unwrap();
    assert_eq!(consumed.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(path).unwrap(), [0, 255, 1]);
    assert!(fs::read(stdout.path()).unwrap().is_empty());
    assert_eq!(fs::read(stderr.path()).unwrap(), b"\xff\0\n\n[truncated]\n");
}

#[tokio::test]
async fn invalid_report_or_failed_stderr_never_reaches_the_destination() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("out");
    fs::write(&path, b"old").unwrap();
    let command = args(&["-o", path.to_str().unwrap()]);
    let consumed = Arc::new(AtomicUsize::new(0));
    let stdout = tempfile::NamedTempFile::new().unwrap();
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    for (exit, cleanup, diagnostic_size, expected) in [
        (None, Cleanup::Confirmed, 0, "exit unknown"),
        (Some(1), Cleanup::Confirmed, 0, "exit 1"),
        (Some(0), Cleanup::Unconfirmed, 0, "Unconfirmed"),
        (Some(0), Cleanup::NotDispatched, 0, "NotDispatched"),
        (
            Some(0),
            Cleanup::Confirmed,
            DIAGNOSTIC_LIMIT + 1,
            "retention limit",
        ),
        (Some(0), Cleanup::Confirmed, 1, "write compiler diagnostics"),
    ] {
        let r = Report {
            exit,
            cleanup,
            diagnostics: vec![0; diagnostic_size],
            ..report(Ok(Artifact(consumed.clone())))
        };
        let error = finish(
            &command,
            r,
            stdout.as_file(),
            &writer,
            std::pin::pin!(pending()),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(expected), "{error:#}");
        assert_eq!(consumed.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read(&path).unwrap(), b"old");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert!(fs::read(stdout.path()).unwrap().is_empty());
}

#[tokio::test]
async fn interrupt_pending_after_acceptance_preserves_destination() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("out");
    fs::write(&path, b"old").unwrap();
    let accepted = report(Ok(Artifact(Arc::default())));
    let error = finish(
        &args(&["-o", path.to_str().unwrap()]),
        accepted,
        &io::stdout(),
        &io::stderr(),
        std::pin::pin!(ready(Ok(()))),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(fs::read(path).unwrap(), b"old");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

struct Session(libp2p::PeerId);

impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(&self.0.to_bytes());
        Ok(())
    }
}

#[tokio::test]
async fn checked_session_passes_bounded_source_and_waits_for_interrupted_cleanup() {
    use crate::auth_cmd::tests::{exercise_client, serve};
    let identity = ww::keys::generate().unwrap();
    let key = ww::keys::to_libp2p(&identity).unwrap();
    let pin = key.public().to_peer_id();
    let terminal = capnp_rpc::new_client(TerminalServer::new(
        identity.verifying_key(),
        capnp_rpc::new_client(Session(pin)),
        authority::user_terminal_domain(&pin),
        EpochGuard::fixed(Epoch::zero()).receiver,
    ));
    let dir = tempdir().unwrap();
    let path = dir.path().join("hello.glia");
    let bytes = b"let main () = ()\n";
    fs::write(&path, bytes).unwrap();
    let command = args(&[path.to_str().unwrap()]);
    let (stop, signal) = oneshot::channel();
    let interrupt = async { signal.await.unwrap() };
    let result = tokio::task::LocalSet::new()
        .run_until(async {
            let (client, stream) = tokio::io::duplex(8192);
            let server = serve(terminal, stream);
            let result = exercise_client(client, pin, key, interrupt, async |session| {
                invoke(&command, session, async |grant, input, interrupt| {
                    assert_eq!(grant.get_peer_id().unwrap(), pin.to_bytes());
                    assert!(!grant.has_runtime());
                    assert_eq!(input, bytes);
                    stop.send(Ok(())).unwrap();
                    interrupt.await.unwrap();
                    tokio::task::yield_now().await;
                    Report {
                        cleanup: Cleanup::Unconfirmed,
                        exit: None,
                        diagnostics: b"interrupted".to_vec(),
                        ..report(Err(anyhow!("no artifact")))
                    }
                })
                .await
            })
            .await;
            server.await.unwrap().unwrap();
            result.unwrap()
        })
        .await;
    let stdout = tempfile::NamedTempFile::new().unwrap();
    let stderr = tempfile::NamedTempFile::new().unwrap();
    let error = finish(
        &command,
        result,
        stdout.as_file(),
        stderr.as_file(),
        std::pin::pin!(pending()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("no artifact"));
    assert!(error.to_string().contains(
        "Warning: The compiler process may still be running; cleanup could not be confirmed."
    ));
    assert_eq!(fs::read(stderr.path()).unwrap(), b"interrupted");
    assert!(fs::read(stdout.path()).unwrap().is_empty());
}

#[test]
fn failure_status_uses_plain_warning_for_unconfirmed_lifecycle_and_keeps_absent_status() {
    let consumed = Arc::new(AtomicUsize::new(0));
    let unconfirmed = Report {
        result: Err(anyhow::anyhow!(
            "session lacks installed source grant: the installed generation lacks bin/glia/assembler.wasm"
        )),
        stage: UNCONFIRMED_DRIVER,
        exit: None,
        cleanup: Cleanup::Unconfirmed,
        ..report(Ok(Artifact(consumed.clone())))
    };
    let error = unconfirmed.accepted().err().expect("expected error");
    let rendered = format!("{error:#}");
    assert_eq!(
        rendered,
        "session lacks installed source grant: the installed generation lacks bin/glia/assembler.wasm\nWarning: The compiler process may still be running; cleanup could not be confirmed."
    );
    for forbidden in [
        "before driver",
        "exit unknown",
        "cleanup Unconfirmed",
        "without a confirmed driver process",
    ] {
        assert!(!rendered.contains(forbidden), "{rendered}");
    }

    let transport = Report {
        result: Err(anyhow::anyhow!(
            "Lost connection while starting the compiler."
        )),
        stage: UNCONFIRMED_DRIVER,
        exit: None,
        cleanup: Cleanup::Unconfirmed,
        ..report(Ok(Artifact(consumed.clone())))
    };
    let error = transport.accepted().err().expect("expected error");
    assert_eq!(
        format!("{error:#}"),
        "Lost connection while starting the compiler.\nWarning: The compiler process may still be running; cleanup could not be confirmed."
    );

    let absent = Report {
        result: Err(anyhow::anyhow!("session lacks installed source grant")),
        stage: BEFORE_DRIVER,
        exit: None,
        cleanup: Cleanup::NotDispatched,
        ..report(Ok(Artifact(consumed)))
    };
    let error = absent.accepted().err().expect("expected error");
    let rendered = format!("{error:#}");
    assert_eq!(
        rendered,
        "compilation failed before driver (exit unknown, cleanup NotDispatched): session lacks installed source grant"
    );
    assert!(!rendered.contains("Warning:"), "{rendered}");
}

#[tokio::test]
async fn warnings_are_absent_for_pre_send_failures_and_successful_compilation() {
    let consumed = Arc::new(AtomicUsize::new(0));
    for (reason, expected) in [
        (
            "session lacks installed source grant",
            "compilation failed before driver (exit unknown, cleanup NotDispatched): session lacks installed source grant",
        ),
        (
            "compilation interrupted",
            "compilation failed before driver (exit unknown, cleanup NotDispatched): compilation interrupted",
        ),
    ] {
        let pre_send = Report {
            result: Err(anyhow::anyhow!(reason)),
            stage: BEFORE_DRIVER,
            exit: None,
            cleanup: Cleanup::NotDispatched,
            ..report(Ok(Artifact(consumed.clone())))
        };
        let rendered = format!("{:#}", pre_send.accepted().err().expect("expected error"));
        assert_eq!(rendered, expected);
        assert!(!rendered.contains("Warning:"), "{rendered}");
    }

    let dir = tempdir().unwrap();
    let path = dir.path().join("out");
    let stdout = tempfile::NamedTempFile::new().unwrap();
    let stderr = tempfile::NamedTempFile::new().unwrap();
    let success = report(Ok(Artifact(consumed.clone())));
    finish(
        &args(&["hello.glia", "-o", path.to_str().unwrap()]),
        success,
        stdout.as_file(),
        stderr.as_file(),
        std::pin::pin!(pending()),
    )
    .await
    .unwrap();
    assert_eq!(fs::read(&path).unwrap(), [0, 255, 1]);
    assert!(fs::read(stdout.path()).unwrap().is_empty());
    assert!(
        fs::read(stderr.path()).unwrap().is_empty(),
        "successful compilation emitted stderr including warnings"
    );
}

#[test]
fn post_process_unconfirmed_cleanup_renders_the_fixed_warning() {
    let consumed = Arc::new(AtomicUsize::new(0));
    let report = Report {
        result: Err(anyhow::anyhow!(
            "source compilation interrupted or transfer failed"
        )),
        stage: "driver",
        exit: None,
        cleanup: Cleanup::Unconfirmed,
        ..report(Ok(Artifact(consumed)))
    };
    let rendered = format!("{:#}", report.accepted().err().expect("expected error"));
    assert_eq!(
        rendered,
        "source compilation interrupted or transfer failed\nWarning: The compiler process may still be running; cleanup could not be confirmed."
    );
}
