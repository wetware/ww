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

fn expect_no_module_match(session: &mut PtySession, draft: &str) -> Result<()> {
    session.send(draft.as_bytes())?;
    session.expect(&format!("# {draft}"))?;
    session.send(b"\t")?;
    session.expect(&format!("# {draft}"))?;
    // The edit after the reply distinguishes the original prefix from a
    // longer auto-accepted spelling that starts with the same bytes.
    session.send(b"!")?;
    session.expect(&format!("# {draft}!"))?;
    session.send(b"\x15")?;
    session.expect("# ")
}

fn module_many_source() -> String {
    (0..41)
        .map(|i| format!("pub let many_{i:02} = {i}\n"))
        .collect()
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn completion_qualified_modules_follow_replacement_and_whiteout() -> Result<()> {
    use std::fs;
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let stdlib = dir.path().join("stdlib");
    fs::create_dir(&stdlib)?;
    let alpha = stdlib.join("alpha.glia");
    let beta = stdlib.join("beta.glia");
    let many = stdlib.join("many.glia");
    let output = stdlib.join("output.glia");
    let alpha_source = "type hidden { Hidden }\n\
         pub type opaque token { Token i32 }\n\
         pub type choice { First Second i32 }\n\
         pub let answer = 21\n\
         pub let double x = x * 2\n";
    fs::write(&alpha, alpha_source)?;
    fs::write(&beta, "pub let beta_value = 7\n")?;
    fs::write(&many, module_many_source())?;
    let output_source =
        "pub let greeting = perform IO::write_string \"not evaluated\"\npub let emit x = perform IO::write_string x\n";
    fs::write(&output, output_source)?;
    let descriptor = install_with(
        &home,
        &kubo,
        Package::Shell,
        &[
            ("lib/glia/stdlib/alpha.glia", &alpha),
            ("lib/glia/stdlib/beta.glia", &beta),
            ("lib/glia/stdlib/many.glia", &many),
            ("lib/glia/stdlib/output.glia", &output),
        ],
    )
    .await?;
    fs::create_dir(home.join("work"))?;

    // Baseline: module-prefix replacement in the middle of a draft, export
    // replacement, truncation without auto-accept, and no evaluation.
    let (mut host, port, _admin) = boot_admin(&home, &kubo, &descriptor, Package::Shell).await?;
    let mut session = PtySession::open("modules", &home, &port, false)?;

    session.phrase("let previous = 21", "- : i32 = 21")?;
    let queries_start = session.transcript.len();
    session.send(b"let x = al + 1")?;
    session.expect("# let x = al + 1")?;
    session.send(&b"\x1b[D".repeat(4))?;
    session.send(b"\t")?;
    session.expect("# let x = alpha + 1")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.send(b"let x = alpha::dou + 1")?;
    session.expect("# let x = alpha::dou + 1")?;
    session.send(&b"\x1b[D".repeat(4))?;
    session.send(b"\t")?;
    session.expect("# let x = alpha::double + 1")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    // Public type names and non-opaque constructors complete; private types
    // and opaque constructors stay hidden.
    for (draft, completed) in [
        ("alpha::cho", "# alpha::choice"),
        ("alpha::tok", "# alpha::token"),
        ("alpha::Fir", "# alpha::First"),
    ] {
        session.send(draft.as_bytes())?;
        session.expect(&format!("# {draft}"))?;
        session.send(b"\t")?;
        session.expect(completed)?;
        session.send(b"\x15")?;
        session.expect("# ")?;
    }
    expect_no_module_match(&mut session, "alpha::Tok")?;
    expect_no_module_match(&mut session, "alpha::Hid")?;

    // A module with an impure initializer exposes checked exports without
    // running the initializer or evaluating the completion draft.
    session.send(b"output::")?;
    session.expect("# output::")?;
    session.send(b"\t")?;
    session.expect("greeting")?;
    session.expect("(1/2)")?;
    session.send(b"\t")?;
    session.expect("emit")?;
    session.expect("(2/2)")?;
    session.expect("fn/1")?;
    session.send(b"\x1b")?;
    session.expect("# output::")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.send(b"many::many_")?;
    session.expect("# many::many_")?;
    session.send(b"\t")?;
    session.expect("(1/32)")?;
    session.expect("…")?;
    session.send(b"\x1b")?;
    session.expect("# many::many_")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.send(b"many::many_")?;
    session.expect("# many::many_")?;
    session.send(b"\t")?;
    session.expect("(1/32)")?;
    session.send(b"\r")?;
    session.expect("# many::many_00")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    // The last export is beyond the first response. Only it matches.
    session.send(b"many::many_4")?;
    session.expect("# many::many_4")?;
    session.send(b"\t")?;
    session.expect("# many::many_40")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    // Include bytes already consumed by expect, including output before a
    // candidate or redraw and output split across PTY reads.
    let output: Vec<_> = session.transcript[queries_start..]
        .iter()
        .filter(|(input, _)| !input)
        .flat_map(|(_, bytes)| bytes.iter().copied())
        .collect();
    let output = String::from_utf8_lossy(&output);
    ensure!(
        !output.contains("not evaluated") && !output.contains("- : "),
        "completion ran an initializer or evaluated input: {output:?}"
    );
    session.phrase("previous + 1", "- : i32 = 22")?;
    session.close()?;
    host.kill().await?;

    // Effective FHS replacement: overlay alpha.glia; its visible exports are
    // the replacement source, while unshadowed beta.glia remains available.
    let overlay = home.join("overlay");
    fs::create_dir(&overlay)?;
    let replacement = b"pub let replaced = 42\n";
    fs::write(overlay.join("alpha.glia"), replacement)?;
    let (mut host, port, _admin) = boot_admin_with(
        &home,
        &kubo,
        &descriptor,
        Package::Shell,
        &[format!("{}:/lib/glia/stdlib", overlay.display())],
        Some(ExpectedChange::Replaced(
            "lib/glia/stdlib/alpha.glia",
            replacement,
        )),
    )
    .await?;
    let mut session = PtySession::open("modules-replaced", &home, &port, false)?;

    session.send(b"alpha::rep")?;
    session.expect("# alpha::rep")?;
    session.send(b"\t")?;
    session.expect("# alpha::replaced")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.send(b"let x = beta::beta")?;
    session.expect("# let x = beta::beta")?;
    session.send(b"\t")?;
    session.expect("# let x = beta::beta_value")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    expect_no_module_match(&mut session, "alpha::ans")?;

    session.close()?;
    host.kill().await?;

    // Effective FHS whiteout: remove beta.glia; beta disappears while alpha
    // remains available.
    let whiteout = timeout(
        LIMIT,
        cli(&home)
            .env("IPFS_API", &kubo.url)
            .args(["image", "whiteout", "/lib/glia/stdlib/beta.glia"])
            .output(),
    )
    .await??;
    ensure!(
        whiteout.status.success(),
        "whiteout failed: {}",
        String::from_utf8_lossy(&whiteout.stderr)
    );
    let whiteout = String::from_utf8(whiteout.stdout)?.trim().to_owned();
    ensure!(!whiteout.is_empty(), "missing whiteout descriptor CID");
    let (mut host, port, _admin) = boot_admin_with(
        &home,
        &kubo,
        &descriptor,
        Package::Shell,
        &[format!("/ipfs/{whiteout}")],
        Some(ExpectedChange::Removed("lib/glia/stdlib/beta.glia")),
    )
    .await?;
    let mut session = PtySession::open("modules-whiteout", &home, &port, false)?;

    expect_no_module_match(&mut session, "let x = be")?;

    expect_no_module_match(&mut session, "beta::beta")?;

    session.send(b"alpha::dou")?;
    session.expect("# alpha::dou")?;
    session.send(b"\t")?;
    session.expect("# alpha::double")?;
    session.send(b"\x15")?;
    session.expect("# ")?;

    session.close()?;
    host.kill().await?;
    eprintln!(
        "installed module completion PTY: replacement ranges, truncation/no auto-accept, overlay replacement and FHS whiteout passed"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source+shell installation, isolated Kubo and PTY"]
async fn continuation_indentation_installed_pty() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::Shell).await?;
    let home = dir.path().canonicalize()?;
    let mut session = PtySession::open("indent", &home, &port, false)?;

    session.send(b"let answer = if true then")?;
    session.expect("# let answer = if true then")?;
    session.send(b"\r")?;
    session.expect("let answer = if true then\\n  ")?;
    session.send(b"21 else 22")?;
    session.expect("21 else 22")?;
    session.send(b"\x07")?;
    session.expect("- : i32 = 21")?;
    session.expect("# ")?;
    session.phrase("answer", "- : i32 = 21")?;

    session.close()?;
    host.kill().await?;
    eprintln!("installed continuation PTY: incomplete Enter indented and submitted cleanly");
    Ok(())
}
