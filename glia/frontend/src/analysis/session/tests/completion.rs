use super::*;
use std::time::Instant;

fn candidates(completion: &Completion) -> Vec<(String, bool, usize)> {
    completion
        .candidates
        .iter()
        .map(|c| (c.name.clone(), c.function, c.arity))
        .collect()
}

#[test]
fn completion_discovers_newest_visible_names_and_functions() {
    let mut s = State::default();
    bind(&mut s, "let value = 21");
    bind(&mut s, "let value_count x = x");
    bind(&mut s, "let double x = x * 2");
    let revision = s.revision;
    let head = s.directory.history().head();

    let completion = s.completion("let val", 7, CompletionLimits::default());
    assert_eq!(completion.range, 4..7);
    assert_eq!(completion.prefix, "val");
    assert_eq!(
        candidates(&completion),
        vec![
            ("value_count".to_owned(), true, 1),
            ("value".to_owned(), false, 0),
        ]
    );
    assert!(!completion.truncated);
    // A read-only query never advances the frontend revision or republishes.
    assert_eq!(s.revision, revision);
    assert_eq!(s.directory.history().head(), head);
}

#[test]
fn completion_shadowing_returns_the_newest_publication_first() {
    let mut s = State::default();
    bind(&mut s, "let value = 21");
    bind(&mut s, "let value_count x = x");
    bind(&mut s, "let value = 22");

    let completion = s.completion("let val", 7, CompletionLimits::default());
    assert_eq!(
        candidates(&completion),
        vec![
            ("value".to_owned(), false, 0),
            ("value_count".to_owned(), true, 1),
        ]
    );
}

#[test]
fn completion_suppresses_non_identifier_and_token_start_contexts() {
    let mut s = State::default();
    bind(&mut s, "let value = 21");

    // Inside a string token.
    let string = s.completion("let s = \"val", 12, CompletionLimits::default());
    assert!(string.candidates.is_empty());
    assert_eq!(string.range, 12..12);

    // At the start of an identifier with a suffix present.
    let start = s.completion("let value", 4, CompletionLimits::default());
    assert!(start.candidates.is_empty());

    // Leading whitespace before an identifier still completes that token.
    let indent = s.completion("  val", 5, CompletionLimits::default());
    assert_eq!(indent.range, 2..5);
    assert_eq!(candidates(&indent), vec![("value".to_owned(), false, 0)]);
}

#[test]
fn completion_candidate_bounds_are_truncated_not_definitive() {
    let mut s = State::default();
    for i in 0..8 {
        bind(&mut s, &format!("let value{i} = {i}"));
    }

    let limited = s.completion(
        "let val",
        7,
        CompletionLimits {
            max_candidates: 2,
            max_response_bytes: 8192,
            max_observation_bytes: 4096,
            max_observation_tokens: 512,
        },
    );
    assert_eq!(limited.candidates.len(), 2);
    assert!(limited.truncated);

    // The default bound returns all eight and is definitive.
    let full = s.completion("let val", 7, CompletionLimits::default());
    assert_eq!(full.candidates.len(), 8);
    assert!(!full.truncated);
}

#[test]
fn completion_unique_old_match_beyond_128_newer_definitions_is_found() {
    let mut s = State::default();
    bind(&mut s, "let ancient_value = 1");
    for i in 0..200 {
        bind(&mut s, &format!("let newer{i:03} = {i}"));
    }

    // Every visible definition is eligible regardless of age: the unique
    // match is found past more than 128 newer definitions, is not truncated,
    // and is therefore safe for automatic acceptance.
    let completion = s.completion("let ancient", 11, CompletionLimits::default());
    assert_eq!(completion.range, 4..11);
    assert_eq!(
        candidates(&completion),
        vec![("ancient_value".to_owned(), false, 0)]
    );
    assert!(!completion.truncated);
}

#[test]
fn completion_oversized_directory_stays_bounded_and_honest() {
    let mut s = State::default();
    for i in 0..2_000 {
        bind(&mut s, &format!("let item{i:04} = {i}"));
    }
    assert!(s.directory.entries.len() > 1_000);

    // Bounds limit only the answer: newest matches come first, capped by
    // the candidate bound, with honest truncation.
    let start = Instant::now();
    let completion = s.completion("let item19", 10, CompletionLimits::default());
    let elapsed = start.elapsed();
    assert_eq!(completion.candidates.len(), 32);
    assert!(completion.truncated);
    assert_eq!(
        completion.candidates.first().map(|c| c.name.as_str()),
        Some("item1999")
    );
    assert!(elapsed.as_millis() < 100, "{elapsed:?}");

    // The oldest definition is still eligible: a unique match beyond
    // thousands of newer definitions is found and definitive.
    let old = s.completion("let item0000", 12, CompletionLimits::default());
    assert_eq!(candidates(&old), vec![("item0000".to_owned(), false, 0)]);
    assert!(!old.truncated);
    assert!(start.elapsed().as_millis() < 100);
}

#[test]
fn completion_empty_prefix_browses_recent_publications() {
    let mut s = State::default();
    bind(&mut s, "let alpha = 1");
    bind(&mut s, "let beta x = x");
    bind(&mut s, "let gamma = 3");

    // An empty draft (cursor 0, no token at the cursor) browses the newest
    // publications. The native editor routes whitespace-only prefixes to
    // indentation, so this path arises from an empty draft or a cursor
    // resting in trailing whitespace after the last token.
    let completion = s.completion("", 0, CompletionLimits::default());
    assert_eq!(completion.range, 0..0);
    assert_eq!(completion.prefix, "");
    assert_eq!(
        candidates(&completion),
        vec![
            ("gamma".to_owned(), false, 0),
            ("beta".to_owned(), true, 1),
            ("alpha".to_owned(), false, 0),
        ]
    );
    assert!(!completion.truncated);

    let gap = s.completion("let alpha = 1  ", 15, CompletionLimits::default());
    assert_eq!(gap.prefix, "");
    assert_eq!(gap.candidates.len(), 3);
    assert!(!gap.truncated);
}

#[test]
fn completion_response_byte_budget_truncates_candidates() {
    let mut s = State::default();
    for i in 0..10 {
        bind(
            &mut s,
            &format!("let abcdefghijklmnopqrstuvwxyz{i:02} = {i}"),
        );
    }

    // Each candidate projects name+20 bytes (the bounded wire-shape
    // envelope). A 28-byte name projects 48, so a 96-byte budget fits
    // exactly two and reports honest truncation.
    let completion = s.completion(
        "let abcdefghijklmnopqr",
        22,
        CompletionLimits {
            max_candidates: 32,
            max_response_bytes: 96,
            max_observation_bytes: 4096,
            max_observation_tokens: 512,
        },
    );
    assert_eq!(completion.candidates.len(), 2);
    assert!(completion.truncated);
    assert_eq!(
        completion.candidates[0].name,
        "abcdefghijklmnopqrstuvwxyz09"
    );
    assert_eq!(
        completion.candidates[1].name,
        "abcdefghijklmnopqrstuvwxyz08"
    );
}

#[test]
fn completion_inside_a_token_answers_the_whole_token_range() {
    let mut s = State::default();
    bind(&mut s, "let level = 1");
    bind(&mut s, "let lever x = x");

    // Cursor strictly inside the identifier: the range covers the whole
    // token, so acceptance replaces it atomically; the prefix is the text
    // before the cursor.
    let completion = s.completion("let level", 7, CompletionLimits::default());
    assert_eq!(completion.range, 4..9);
    assert_eq!(completion.prefix, "lev");
    assert_eq!(
        candidates(&completion),
        vec![
            ("lever".to_owned(), true, 1),
            ("level".to_owned(), false, 0),
        ]
    );
}

#[test]
fn completion_suppresses_invalid_cursors_at_a_valid_boundary() {
    let mut s = State::default();
    bind(&mut s, "let value = 21");
    let text = "let café = 21";

    // A cursor inside a multibyte character is suppressed at the floored
    // boundary, never as a range that would panic on slicing.
    let inside = text.find('é').unwrap() + 1;
    assert!(!text.is_char_boundary(inside));
    let completion = s.completion(text, inside, CompletionLimits::default());
    assert!(completion.candidates.is_empty());
    assert!(text.is_char_boundary(completion.range.start));
    assert_eq!(
        completion.range,
        completion.range.start..completion.range.start
    );

    // A cursor past the end is suppressed at the (valid) end boundary.
    let past = s.completion(text, text.len() + 5, CompletionLimits::default());
    assert!(past.candidates.is_empty());
    assert!(text.is_char_boundary(past.range.start));
    assert_eq!(past.range, past.range.start..past.range.start);
}

#[test]
fn completion_shadowing_across_kinds_reports_the_newest_metadata() {
    let mut s = State::default();
    bind(&mut s, "let dual = 1");
    bind(&mut s, "let dual x = x");

    // The name is bound once: the newest publication's kind and arity win.
    let completion = s.completion("let dual", 8, CompletionLimits::default());
    assert_eq!(candidates(&completion), vec![("dual".to_owned(), true, 1)]);
}

#[test]
fn completion_is_isolated_per_session_directory() {
    let mut a = State::default();
    bind(&mut a, "let secret_value = 1");
    let mut b = State::default();
    bind(&mut b, "let public_value = 2");

    let in_a = a.completion("let secret", 10, CompletionLimits::default());
    assert_eq!(
        candidates(&in_a),
        vec![("secret_value".to_owned(), false, 0)]
    );

    // B's directory is fully scanned, so an empty answer is definitive: one
    // session's publications never appear in another session's completion.
    let in_b = b.completion("let secret", 10, CompletionLimits::default());
    assert!(in_b.candidates.is_empty());
    assert!(!in_b.truncated);
}

#[test]
fn completion_probe_latency() {
    // A representative long session: 2,000 visible definitions.
    let mut s = State::default();
    for i in 0..2_000 {
        bind(&mut s, &format!("let item{i:04} = {i}"));
    }
    let iterations = 2_000;
    let start = Instant::now();
    for _ in 0..iterations {
        let completion = s.completion("let item19", 10, CompletionLimits::default());
        std::hint::black_box((completion.candidates.len(), completion.truncated));
    }
    let hit = start.elapsed();
    let start = Instant::now();
    for _ in 0..iterations {
        let completion = s.completion("let zzzz", 8, CompletionLimits::default());
        std::hint::black_box((completion.candidates.len(), completion.truncated));
    }
    let miss = start.elapsed();
    let per = |d: std::time::Duration| d.as_nanos() as f64 / iterations as f64;
    println!(
        "candidate probe: entries={} bounded_hit_ns_per_query={:.0} full_scan_miss_ns_per_query={:.0}",
        s.directory.entries.len(),
        per(hit),
        per(miss)
    );
    assert!(per(hit) < 1_000_000.0);
    assert!(per(miss) < 1_000_000.0);
}
