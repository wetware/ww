//! Installed shell PTY qualification for read-only completion and
//! client-owned persistent history: the real signed shell Cell is driven
//! through private PTYs over the production protocol.
use super::shim_forwarding::PtySession;
use super::*;
use std::time::{Duration, Instant};

const FUNCTION: &str = "- : i32 -> i32 = <fun>";

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn completion_installed_pty() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    let mut session = PtySession::open("completion", &home, &port, false)?;

    // Publish visible session bindings and a function.
    session.phrase("let value = 21", "- : i32 = 21")?;
    session.phrase("let value_count x = x * 1", FUNCTION)?;

    // Prefix completion from the authoritative Cell directory. The newest
    // matching spelling is offered first; double does not match `val`.
    session.send(b"let val")?;
    session.expect("# let val")?;
    let query = Instant::now();
    session.send(b"\t")?;
    session.expect("value_count")?;
    eprintln!("installed completion query latency={:?}", query.elapsed());
    session.expect("(1/2)")?;

    // Tab cycles candidates; Escape dismisses without changing the draft.
    session.send(b"\t")?;
    session.expect("(2/2)")?;
    session.send(b"\x1b")?;
    session.expect("# let val")?;

    // Accept the second candidate as an ordinary edit. Enter here must not
    // submit; completing the expression requires an explicit Enter.
    session.send(b"\x15")?;
    session.expect("# ")?;
    session.send(b"let val")?;
    session.expect("# let val")?;
    session.send(b"\t")?;
    session.expect("value_count")?;
    session.send(b"\t")?;
    session.expect("(2/2)")?;
    let accept = Instant::now();
    session.send(b"\r")?;
    session.expect("# let value")?;
    eprintln!(
        "installed completion acceptance latency={:?}",
        accept.elapsed()
    );

    session.send(b" = 22")?;
    session.expect("# let value = 22")?;
    session.send(b"\r")?;
    session.expect("- : i32 = 22")?;
    session.expect("# ")?;

    if let Ok(path) = std::env::var("WW_COMPLETION_TRANSCRIPT") {
        session.write_transcript(std::path::Path::new(&path))?;
        eprintln!("installed completion PTY transcript written to {path}");
    }
    session.close()?;
    host.kill().await?;
    eprintln!("installed completion PTY: discovery, cycling, dismissal, editable acceptance and explicit submission passed");
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn completion_sessions_are_isolated_under_concurrent_pty() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    let mut a = PtySession::open("concurrent-a", &home, &port, false)?;
    let mut b = PtySession::open("concurrent-b", &home, &port, false)?;

    // Each session publishes into its own authoritative directory.
    a.phrase("let secret_value = 21", "- : i32 = 21")?;
    a.phrase("let secret_other = 7", "- : i32 = 7")?;
    b.phrase("let binder = 1", "- : i32 = 1")?;

    // B's empty answer auto-clears: no menu row, no candidate spelling,
    // and B's draft survives the query.
    b.send(b"let sec")?;
    b.expect("# let sec")?;
    b.send(b"\t")?;
    let quiet = String::from_utf8_lossy(&b.drain_quiet(Duration::from_millis(750))?).into_owned();
    assert!(!quiet.contains("secret"), "B saw A's bindings: {quiet:?}");
    assert!(
        !quiet.contains("(1/"),
        "B rendered a menu from A's directory"
    );
    b.send(b"\x15")?;
    b.expect("# ")?;

    // B's own directory completes: a single candidate auto-accepts as an
    // editable draft, never a submission.
    b.send(b"let bin")?;
    b.expect("# let bin")?;
    b.send(b"\t")?;
    b.expect("# let binder")?;
    b.send(b"\x15")?;
    b.expect("# ")?;

    // A's directory does not see B's binding: the empty answer leaves no
    // trace and A's draft survives.
    a.send(b"let bin")?;
    a.expect("# let bin")?;
    a.send(b"\t")?;
    let quiet = String::from_utf8_lossy(&a.drain_quiet(Duration::from_millis(750))?).into_owned();
    assert!(!quiet.contains("binder"), "A saw B's binding: {quiet:?}");
    a.send(b"\x15")?;
    a.expect("# ")?;

    // A's own directory offers both secret bindings, newest first.
    a.send(b"let sec")?;
    a.expect("# let sec")?;
    a.send(b"\t")?;
    a.expect("secret_other")?;
    a.expect("(1/2)")?;
    a.send(b"\x1b")?;
    a.expect("# let sec")?;
    a.send(b"\x15")?;
    a.expect("# ")?;

    a.close()?;
    b.close()?;
    host.kill().await?;
    eprintln!("installed concurrent completion PTY: per-session isolation passed");
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn completion_interrupt_during_query_keeps_the_session_alive() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    let mut session = PtySession::open("interrupt", &home, &port, false)?;

    // Publish a binding so the query answer is non-empty, then start the
    // query, let the redraw flush, and interrupt while the answer may be
    // in flight. Whichever ordering wins, the session must survive: a
    // held stale answer is dropped and Discarded settles the interrupt.
    session.phrase("let race_value = 7", "- : i32 = 7")?;
    session.send(b"let race")?;
    session.expect("# let race")?;
    session.send(b"\t")?;
    session.expect("# let race")?;
    session.send(b"\x03")?;
    session.expect("^C")?;
    session.expect("# ")?;

    // The session remains fully usable: a fresh query still auto-accepts.
    session.send(b"let race")?;
    session.expect("# let race")?;
    session.send(b"\t")?;
    session.expect("# let race_value")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.close()?;
    host.kill().await?;
    eprintln!("installed completion interrupt PTY: session survived the query interrupt");
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn history_persists_across_restarts_with_fresh_sessions() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;

    // First session: two submitted commands enter the persisted history.
    let mut first = PtySession::open("history-first", &home, &port, false)?;
    first.phrase("let persisted = 41", "- : i32 = 41")?;
    first.phrase("let tail_value = 7", "- : i32 = 7")?;
    first.close()?;
    let file = home.join(".ww").join("shell-history");
    ensure!(file.is_file(), "history file missing: {}", file.display());

    // Second session: a fresh evaluation session. The earlier binding is
    // absent even though its command text is still recallable.
    let mut second = PtySession::open("history-second", &home, &port, false)?;
    second.send(b"persisted")?;
    second.expect("# persisted")?;
    second.send(b"\r")?;
    second.expect("this name is not defined in this scope")?;
    second.expect("# ")?;
    second.send(b"\x15")?;
    second.expect("# ")?;

    // Draft and cursor survive history navigation: Up enters history and
    // Down restores the working draft. Recall restores paste framing, so
    // the continuation prompt marks the multiline draft.
    second.send(b"let working_draft = 1")?;
    second.expect("# let working_draft = 1")?;
    second.send(b"\x1b[A")?;
    second.expect("  let tail_value = 7")?;
    second.send(b"\x1b[B")?;
    second.expect("  let working_draft = 1")?;
    second.discard()?;

    // Up recalls the newest entry as editable text without evaluating it.
    second.send(b"\x1b[A")?;
    second.expect("  let tail_value = 7")?;
    let quiet =
        String::from_utf8_lossy(&second.drain_quiet(Duration::from_millis(400))?).into_owned();
    ensure!(
        !quiet.contains("- : i32"),
        "recall evaluated input: {quiet:?}"
    );

    // Edit the recalled text and submit explicitly: recall restores paste
    // framing, so Enter inserts a newline and Ctrl-G submits.
    second.send(b" + 1")?;
    second.expect("  let tail_value = 7 + 1")?;
    second.send(b"\x07")?;
    second.expect("- : i32 = 8")?;
    second.expect("# ")?;

    // Ctrl-R searches the persisted history and accepts a match into an
    // editable draft, never executing it.
    second.send(b"\x12")?;
    second.expect("^R ")?;
    second.send(b"persisted")?;
    second.expect("^R persisted -> let persisted = 41")?;
    second.send(b"\r")?;
    second.expect("  let persisted = 41")?;
    let quiet =
        String::from_utf8_lossy(&second.drain_quiet(Duration::from_millis(400))?).into_owned();
    ensure!(
        !quiet.contains("- : i32"),
        "search accept evaluated input: {quiet:?}"
    );
    second.discard()?;

    second.close()?;
    host.kill().await?;
    eprintln!("installed history PTY: persistence across restarts, fresh session, editable recall and Ctrl-R search passed");
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn completion_finds_an_old_definition_beyond_128_newer() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    let mut session = PtySession::open("old-definition", &home, &port, false)?;

    session.phrase("let ancient_value = 1", "- : i32 = 1")?;
    for i in 0..130 {
        session.phrase(&format!("let newer_{i} = {i}"), &format!("- : i32 = {i}"))?;
    }

    // Every visible definition is eligible regardless of age: the unique
    // match completes despite more than 128 newer definitions, and a sole
    // untruncated candidate auto-accepts as an editable draft.
    let start = Instant::now();
    session.send(b"let ancient")?;
    session.expect("# let ancient")?;
    session.send(b"\t")?;
    session.expect("# let ancient_value")?;
    eprintln!(
        "installed old-definition completion latency={:?}",
        start.elapsed()
    );
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.close()?;
    host.kill().await?;
    eprintln!("installed completion PTY: old definition found beyond 128 newer definitions");
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn completion_signals_truncation_and_never_auto_accepts() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    let mut session = PtySession::open("truncated", &home, &port, false)?;

    for i in 0..41 {
        session.phrase(&format!("let many_{i:03} = {i}"), &format!("- : i32 = {i}"))?;
    }

    // 41 matches exceed the 32-candidate bound: the answer is truncated, the
    // menu stays open (never auto-accepted) and the truncation marker is
    // visible. Newest-first order selects many_040.
    session.send(b"let many_")?;
    session.expect("# let many_")?;
    session.send(b"\t")?;
    session.expect("many_040")?;
    session.expect("(1/32)")?;
    session.expect("…")?;
    // Explicit acceptance turns the selection into an editable draft.
    session.send(b"\r")?;
    session.expect("# let many_040")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.close()?;
    host.kill().await?;
    eprintln!("installed completion PTY: truncation signalled, no auto-accept");
    Ok(())
}
