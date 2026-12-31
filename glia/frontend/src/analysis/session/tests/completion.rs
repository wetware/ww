use super::*;
use crate::source::FhsLibrary;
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

    let completion = s.completion("let val", 7, CompletionLimits::default(), None);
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

    let completion = s.completion("let val", 7, CompletionLimits::default(), None);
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
    let string = s.completion("let s = \"val", 12, CompletionLimits::default(), None);
    assert!(string.candidates.is_empty());
    assert_eq!(string.range, 12..12);

    // At the start of an identifier with a suffix present.
    let start = s.completion("let value", 4, CompletionLimits::default(), None);
    assert!(start.candidates.is_empty());

    // Leading whitespace before an identifier still completes that token.
    let indent = s.completion("  val", 5, CompletionLimits::default(), None);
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
        None,
    );
    assert_eq!(limited.candidates.len(), 2);
    assert!(limited.truncated);

    // The default bound returns all eight and is definitive.
    let full = s.completion("let val", 7, CompletionLimits::default(), None);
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
    let completion = s.completion("let ancient", 11, CompletionLimits::default(), None);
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
    let completion = s.completion("let item19", 10, CompletionLimits::default(), None);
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
    let old = s.completion("let item0000", 12, CompletionLimits::default(), None);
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
    let completion = s.completion("", 0, CompletionLimits::default(), None);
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

    let gap = s.completion("let alpha = 1  ", 15, CompletionLimits::default(), None);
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
        None,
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
    let completion = s.completion("let level", 7, CompletionLimits::default(), None);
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
    let completion = s.completion(text, inside, CompletionLimits::default(), None);
    assert!(completion.candidates.is_empty());
    assert!(text.is_char_boundary(completion.range.start));
    assert_eq!(
        completion.range,
        completion.range.start..completion.range.start
    );

    // A cursor past the end is suppressed at the (valid) end boundary.
    let past = s.completion(text, text.len() + 5, CompletionLimits::default(), None);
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
    let completion = s.completion("let dual", 8, CompletionLimits::default(), None);
    assert_eq!(candidates(&completion), vec![("dual".to_owned(), true, 1)]);
}

#[test]
fn completion_is_isolated_per_session_directory() {
    let mut a = State::default();
    bind(&mut a, "let secret_value = 1");
    let mut b = State::default();
    bind(&mut b, "let public_value = 2");

    let in_a = a.completion("let secret", 10, CompletionLimits::default(), None);
    assert_eq!(
        candidates(&in_a),
        vec![("secret_value".to_owned(), false, 0)]
    );

    // B's directory is fully scanned, so an empty answer is definitive: one
    // session's publications never appear in another session's completion.
    let in_b = b.completion("let secret", 10, CompletionLimits::default(), None);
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
        let completion = s.completion("let item19", 10, CompletionLimits::default(), None);
        std::hint::black_box((completion.candidates.len(), completion.truncated));
    }
    let hit = start.elapsed();
    let start = Instant::now();
    for _ in 0..iterations {
        let completion = s.completion("let zzzz", 8, CompletionLimits::default(), None);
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

fn library(files: &[(&str, &str)]) -> (tempfile::TempDir, FhsLibrary) {
    let directory = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(directory.path().join(name), text).unwrap();
    }
    let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
    (directory, library)
}

const LIST_SOURCE: &str =
    "let helper = 0\npub let map f x = x\npub let fold f g x = x\npub let length = 0\n";

fn list_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("List.glia", LIST_SOURCE),
        ("Literal.glia", "pub let value = 1\n"),
        ("String.glia", "pub let join left right = left\n"),
    ]
}

#[test]
fn completion_context_covers_module_prefix_and_qualified_cursors() {
    let (_directory, library) = library(&list_files());
    let s = State::default();
    let default = CompletionLimits::default();

    // Module prefix in the middle of a draft replaces the whole token.
    let source = "let x = Li + 1";
    let cursor = source.find("Li").unwrap() + 2;
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, 8..10);
    assert_eq!(completion.prefix, "Li");
    assert_eq!(
        candidates(&completion),
        vec![
            ("List".to_owned(), false, 0),
            ("Literal".to_owned(), false, 0),
        ]
    );
    assert!(!completion.truncated);

    // A cursor inside the token still replaces the token's full span, so a
    // suffix inside the same module spelling cannot survive acceptance.
    let source = "let x = Lix + 1";
    let cursor = source.find("Lix").unwrap() + 2;
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, 8..11);
    assert_eq!(completion.prefix, "Li");
    assert_eq!(
        candidates(&completion),
        vec![
            ("List".to_owned(), false, 0),
            ("Literal".to_owned(), false, 0),
        ]
    );

    // Module prefix before a qualified member replaces only the module token.
    let source = "let x = Li::map + 1";
    let cursor = source.find("Li::").unwrap() + 2;
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, 8..10);
    assert_eq!(completion.prefix, "Li");
    assert_eq!(
        candidates(&completion),
        vec![
            ("List".to_owned(), false, 0),
            ("Literal".to_owned(), false, 0),
        ]
    );

    // A cursor inside an existing module token replaces the whole token and
    // leaves the qualified member suffix outside the replacement range.
    let source = "let x = List::map + 1";
    let cursor = source.find("List::map").unwrap() + 2;
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, 8..12);
    assert_eq!(completion.prefix, "Li");
    assert_eq!(
        candidates(&completion),
        vec![
            ("List".to_owned(), false, 0),
            ("Literal".to_owned(), false, 0),
        ]
    );

    // `Module::` at the cursor has an empty replacement range after `::`.
    let source = "let x = List:: + 1";
    let cursor = source.find("List::").unwrap() + "List::".len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, cursor..cursor);
    assert_eq!(completion.prefix, "");
    assert_eq!(
        candidates(&completion),
        vec![
            ("map".to_owned(), true, 2),
            ("fold".to_owned(), true, 3),
            ("length".to_owned(), false, 0),
        ]
    );

    // Whitespace after `Module::` still completes the module's exports.
    let source = "let x = List::  + 1";
    let cursor = source.find("List:: ").unwrap() + "List:: ".len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, cursor..cursor);
    assert_eq!(completion.prefix, "");
    assert_eq!(completion.candidates.len(), 3);

    // `Module::prefix` in the middle of a draft replaces only the export
    // token and preserves surrounding source.
    let source = "let x = List::fo + 1";
    let cursor = source.find("List::fo").unwrap() + "List::fo".len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, 14..16);
    assert_eq!(completion.prefix, "fo");
    assert_eq!(candidates(&completion), vec![("fold".to_owned(), true, 3)]);

    // A cursor inside the export prefix still replaces the whole export token.
    let source = "let x = List::fod + 1";
    let cursor = source.find("List::fod").unwrap() + "List::fo".len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert_eq!(completion.range, 14..17);
    assert_eq!(completion.prefix, "fo");
    assert_eq!(candidates(&completion), vec![("fold".to_owned(), true, 3)]);
}

#[test]
fn completion_preserves_adjacent_delimiters_and_only_offers_modules_before_separator() {
    let (_directory, library) = library(&[("list.glia", LIST_SOURCE)]);
    let mut s = State::default();
    bind(&mut s, "let list_value = 1");
    let limits = CompletionLimits::default();
    for (draft, cursor, range, name) in [
        ("(li::map)", 3, 1..3, "list"),
        ("(list::fo)", 9, 7..9, "fold"),
        ("list::fo+1", 8, 6..8, "fold"),
    ] {
        let answer = s.completion(draft, cursor, limits, Some(&library));
        assert_eq!(answer.range, range, "{draft}");
        assert_eq!(answer.candidates.len(), 1, "{draft}");
        assert_eq!(answer.candidates[0].name, name);
        assert!(!answer.truncated);
    }
    let empty = s.completion("(list::)", 7, limits, Some(&library));
    assert_eq!(empty.range, 7..7);
    assert_eq!(empty.candidates.len(), 3);
    let absent = s.completion("list_v::map", 6, limits, Some(&library));
    assert!(absent.candidates.is_empty());
}

#[test]
fn completion_module_prefix_merges_bindings_and_modules_without_duplicates() {
    let (_directory, library) = library(&[
        ("mode.glia", "let value = 1\n"),
        ("mode_extra.glia", "let value = 2\n"),
        ("other.glia", "let value = 3\n"),
    ]);
    let mut s = State::default();
    bind(&mut s, "let mode = 1");
    let completion = s.completion("mod", 3, CompletionLimits::default(), Some(&library));
    assert_eq!(completion.range, 0..3);
    assert_eq!(completion.prefix, "mod");
    assert_eq!(
        candidates(&completion),
        vec![
            ("mode".to_owned(), false, 0),
            ("mode_extra".to_owned(), false, 0),
        ]
    );
    assert!(!completion.truncated);
}

#[test]
fn completion_exports_use_only_visible_checked_candidates() {
    let (_directory, library) = library(&[
        ("List.glia", LIST_SOURCE),
        ("Broken.glia", "let value = \n"),
        ("MissingDependency.glia", "let value = Absent::value\n"),
        (
            "Output.glia",
            "pub let greeting = perform IO::write_string \"not evaluated\"\npub let emit x = perform IO::write_string x\n",
        ),
    ]);
    let s = State::default();
    let default = CompletionLimits::default();

    let visible = s.completion("List::le", 8, default, Some(&library));
    assert_eq!(visible.range, 6..8);
    assert_eq!(visible.prefix, "le");
    assert_eq!(candidates(&visible), vec![("length".to_owned(), false, 0)]);
    assert!(!visible.truncated);

    // Impure initializers are checked, never run, and their checked exports
    // remain visible with function metadata.
    let output = s.completion("Output::", 8, default, Some(&library));
    assert_eq!(output.range, 8..8);
    assert_eq!(
        candidates(&output),
        vec![
            ("greeting".to_owned(), false, 0),
            ("emit".to_owned(), true, 1),
        ]
    );
    assert!(!output.truncated);

    // An absent module is a definitive empty answer, not truncation.
    let missing = s.completion("Missing::ma", 11, default, Some(&library));
    assert_eq!(missing.range, 9..11);
    assert_eq!(missing.prefix, "ma");
    assert!(missing.candidates.is_empty());
    assert!(!missing.truncated);

    // Language, parse and resolution diagnostics are definitive empty
    // answers, not resource truncation.
    let broken = s.completion("Broken::", 8, default, Some(&library));
    assert_eq!(broken.range, 8..8);
    assert!(broken.candidates.is_empty());
    assert!(!broken.truncated);

    let dependency = s.completion(
        "MissingDependency::",
        "MissingDependency::".len(),
        default,
        Some(&library),
    );
    assert!(dependency.candidates.is_empty());
    assert!(!dependency.truncated);
}

#[test]
fn completion_filters_before_limiting_and_keeps_dependency_exports_out() {
    let (_directory, library) = library(&[
        ("Base.glia", "pub let hidden = 1\n"),
        (
            "Wrapper.glia",
            "pub let first = Base::hidden\npub let tail x = x\n",
        ),
    ]);
    let mut s = State::default();
    bind(&mut s, "let hidden_local = 2");
    let single = CompletionLimits {
        max_candidates: 1,
        ..CompletionLimits::default()
    };
    for (draft, expected) in [
        ("Wr", vec![("Wrapper".to_owned(), false, 0)]),
        ("Wrapper::ta", vec![("tail".to_owned(), true, 1)]),
        ("Wrapper::hi", vec![]),
    ] {
        let reply = s.completion(draft, draft.len(), single, Some(&library));
        assert_eq!(candidates(&reply), expected, "{draft}");
        assert!(!reply.truncated, "{draft}");
    }
}

#[test]
fn completion_matches_late_module_names_and_exports_before_response_limits() {
    let limits = CompletionLimits::default();
    let (directory, library) = library(&[]);
    let mut source = String::new();
    // Put the unique matches past a full response in both directory sort
    // order and public export declaration order.
    for i in 0..limits.max_candidates {
        std::fs::write(directory.path().join(format!("Module{i}.glia")), "").unwrap();
        source.push_str(&format!("pub let item{i} = {i}\n"));
    }
    source.push_str("pub let item_tail x = x\n");
    std::fs::write(directory.path().join("ModuleTail.glia"), source).unwrap();

    let s = State::default();
    for (broad, narrow, name, function, arity) in [
        ("Module", "ModuleT", "ModuleTail", false, 0),
        (
            "ModuleTail::item",
            "ModuleTail::item_t",
            "item_tail",
            true,
            1,
        ),
    ] {
        let full = s.completion(broad, broad.len(), limits, Some(&library));
        assert_eq!(full.candidates.len(), limits.max_candidates, "{broad}");
        assert!(full.truncated, "{broad}");
        assert!(full.candidates.iter().all(|c| c.name != name), "{broad}");

        for max_response_bytes in [limits.max_response_bytes, 40] {
            let budget = CompletionLimits {
                max_response_bytes,
                ..limits
            };
            let reply = s.completion(narrow, narrow.len(), budget, Some(&library));
            assert_eq!(
                candidates(&reply),
                vec![(name.to_owned(), function, arity)],
                "{narrow}"
            );
            assert!(!reply.truncated, "{narrow}");
        }
    }
}

#[test]
fn completion_reports_incomplete_when_module_exceeds_source_budget() {
    // At the read limit the name and path exceed the source table budget.
    // One byte later the file read itself exceeds the allowance.
    let limit = crate::lookup::MODULE_LIMITS.max_source_bytes;
    for size in [limit, limit + 1] {
        let text = " ".repeat(size);
        let (_directory, library) = library(&[("Large.glia", &text)]);
        let reply =
            State::default().completion("Large::", 7, CompletionLimits::default(), Some(&library));
        assert!(reply.candidates.is_empty());
        assert!(reply.truncated, "size={size}");
    }
}

#[test]
fn completion_exports_include_public_types_and_constructors() {
    let (_directory, library) = library(&[(
        "Data.glia",
        "type hidden { Hidden }\n\
         pub type opaque port { Port i32 }\n\
         pub type choice { First Second i32 }\n\
         pub let value = 1\n",
    )]);
    let s = State::default();
    let completion = s.completion("Data::", 6, CompletionLimits::default(), Some(&library));
    assert_eq!(completion.range, 6..6);
    assert_eq!(completion.prefix, "");
    assert_eq!(
        candidates(&completion),
        vec![
            ("port".to_owned(), false, 0),
            ("choice".to_owned(), false, 0),
            ("First".to_owned(), false, 0),
            ("Second".to_owned(), false, 0),
            ("value".to_owned(), false, 0),
        ]
    );
    assert!(!completion.truncated);

    // An opaque constructor and a private type stay hidden.
    let hidden = s.completion("Data::Hid", 9, CompletionLimits::default(), Some(&library));
    assert!(hidden.candidates.is_empty());
    assert!(!hidden.truncated);
    let opaque_constructor =
        s.completion("Data::Po", 8, CompletionLimits::default(), Some(&library));
    assert!(opaque_constructor.candidates.is_empty());
    assert!(!opaque_constructor.truncated);

    let constructor = s.completion("Data::Fir", 9, CompletionLimits::default(), Some(&library));
    assert_eq!(
        candidates(&constructor),
        vec![("First".to_owned(), false, 0)]
    );
}

#[test]
fn completion_reports_provider_read_failure_as_truncated() {
    let (directory, library) = library(&[]);
    std::fs::write(directory.path().join("Binary.glia"), [0xff, 0xfe]).unwrap();
    let reply =
        State::default().completion("Binary::", 8, CompletionLimits::default(), Some(&library));
    assert!(reply.candidates.is_empty());
    assert!(reply.truncated);
}

#[test]
fn completion_module_and_export_bounds_signal_truncation() {
    let (_directory, library) = library(&[
        ("alpha_one.glia", "let value = 1\n"),
        ("alpha_two.glia", "let value = 2\n"),
        ("alpha_three.glia", "let value = 3\n"),
        (
            "Alpha.glia",
            "pub let many_one = 1\npub let many_two x = x\npub let many_three = 3\n",
        ),
        (
            "Long.glia",
            "pub let abcdefghijklmnopqrstuvwxyz01 = 0\npub let abcdefghijklmnopqrstuvwxyz02 = 0\n",
        ),
    ]);
    let s = State::default();
    let single = CompletionLimits {
        max_candidates: 1,
        ..CompletionLimits::default()
    };

    let module = s.completion("alp", 3, single, Some(&library));
    assert_eq!(
        candidates(&module),
        vec![("alpha_one".to_owned(), false, 0)]
    );
    assert!(module.truncated);

    let export = s.completion("Alpha::many_", 11, single, Some(&library));
    assert_eq!(export.range, 7..12);
    assert_eq!(candidates(&export), vec![("many_one".to_owned(), false, 0)]);
    assert!(export.truncated);

    // The response byte budget applies equally to module exports: the sole
    // returned candidate is incomplete, so the answer is truncated.
    let budget = CompletionLimits {
        max_response_bytes: 60,
        ..CompletionLimits::default()
    };
    let limited = s.completion("Long::abcdefghijklmnopqr", 24, budget, Some(&library));
    assert_eq!(
        candidates(&limited),
        vec![("abcdefghijklmnopqrstuvwxyz01".to_owned(), false, 0)]
    );
    assert!(limited.truncated);
}

#[test]
fn completion_qualified_contexts_suppress_invalid_or_incomplete_positions() {
    let (_directory, library) = library(&list_files());
    let s = State::default();
    let default = CompletionLimits::default();

    // At the start of an existing export token, no completion applies.
    let source = "List::map";
    let cursor = "List::".len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert!(completion.candidates.is_empty());
    assert_eq!(completion.range, cursor..cursor);

    let source = "List:|:map";
    let cursor = "List:".len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert!(completion.candidates.is_empty());
    assert_eq!(completion.range, cursor..cursor);

    // A keyword cannot be a module export token.
    let source = "List::if";
    let cursor = source.len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert!(completion.candidates.is_empty());
    assert_eq!(completion.range, cursor..cursor);

    // A qualifier without a module identifier is suppressed, not treated as
    // an unqualified binding completion.
    let source = "::ma";
    let cursor = source.len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert!(completion.candidates.is_empty());
    assert_eq!(completion.range, cursor..cursor);

    // Strings remain suppressed.
    let source = "\"List::ma";
    let cursor = source.len();
    let completion = s.completion(source, cursor, default, Some(&library));
    assert!(completion.candidates.is_empty());
    assert_eq!(completion.range, cursor..cursor);
}

#[test]
fn completion_truncated_observation_suppresses_qualified_answers() {
    let (_directory, library) = library(&list_files());
    let s = State::default();
    let limits = CompletionLimits {
        max_observation_bytes: 4,
        ..CompletionLimits::default()
    };
    let source = "List::map";
    let completion = s.completion(source, source.len(), limits, Some(&library));
    assert!(completion.candidates.is_empty());
    assert!(completion.truncated);
    assert_eq!(completion.range, source.len()..source.len());
}

#[test]
fn completion_incomplete_module_lookup_never_returns_definitive_answer() {
    let (directory, library) = library(&[("List.glia", LIST_SOURCE)]);
    let mut s = State::default();
    bind(&mut s, "let list_value = 1");
    std::fs::remove_dir_all(directory.path()).unwrap();
    let completion = s.completion("li", 2, CompletionLimits::default(), Some(&library));
    assert_eq!(
        candidates(&completion),
        vec![("list_value".to_owned(), false, 0)]
    );
    assert!(completion.truncated);

    let module = s.completion("List::", 6, CompletionLimits::default(), Some(&library));
    assert_eq!(module.range, 6..6);
    assert!(module.candidates.is_empty());
    assert!(module.truncated);
}

#[test]
fn completion_qualified_queries_do_not_publish_or_change_revision() {
    let (_directory, library) = library(&[
        ("List.glia", LIST_SOURCE),
        (
            "Output.glia",
            "pub let greeting = perform IO::write_string \"not evaluated\"\npub let emit x = perform IO::write_string x\n",
        ),
    ]);
    let mut s = State::default();
    bind(&mut s, "let value = 21");
    let revision = s.revision;
    let entries = s.directory.entries.len();
    let values = s.directory.values.len();
    let head = s.directory.history().head();
    let default = CompletionLimits::default();

    for (source, cursor) in [
        ("let x = Li", 10),
        ("let x = List::", 14),
        ("let x = List::ma", 16),
        ("let x = Output::", 16),
    ] {
        let completion = s.completion(source, cursor, default, Some(&library));
        assert!(!completion.candidates.is_empty(), "{source}");
    }

    // Qualified completion is read-only: no evaluation, publication,
    // revision advance or replay of earlier source.
    assert_eq!(s.revision, revision);
    assert_eq!(s.directory.entries.len(), entries);
    assert_eq!(s.directory.values.len(), values);
    assert_eq!(s.directory.history().head(), head);
}

#[test]
fn completion_without_library_exposes_qualified_ranges_without_candidates() {
    let s = State::default();
    let default = CompletionLimits::default();

    let source = "let x = Li + 1";
    let cursor = source.find("Li").unwrap() + 2;
    let prefix = s.completion(source, cursor, default, None);
    assert_eq!(prefix.range, 8..10);
    assert_eq!(prefix.prefix, "Li");
    assert!(prefix.candidates.is_empty());
    assert!(!prefix.truncated);

    let source = "let x = List:: + 1";
    let cursor = source.find("List::").unwrap() + "List::".len();
    let empty = s.completion(source, cursor, default, None);
    assert_eq!(empty.range, cursor..cursor);
    assert_eq!(empty.prefix, "");
    assert!(empty.candidates.is_empty());
    assert!(!empty.truncated);

    let source = "let x = List::fo + 1";
    let cursor = source.find("List::fo").unwrap() + "List::fo".len();
    let export = s.completion(source, cursor, default, None);
    assert_eq!(export.range, 14..16);
    assert_eq!(export.prefix, "fo");
    assert!(export.candidates.is_empty());
    assert!(!export.truncated);
}
