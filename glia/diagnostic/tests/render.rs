use glia_diagnostic::{
    geometry, human as render_human, human_detailed, human_observation, json as render_json,
    json_observation, Limits, Report, Source, SCHEMA,
};
use glia_frontend::{
    analysis::{analyze, analyze_with_prelude, Failure as CheckFailure, Prelude},
    command::{EmitFailure, Failure as CommandFailure, IrFailure, SpecializationFailure},
    diagnostic::{Class, Detail, Stage},
    types::{Constructor, Origin},
    Diagnostic, DiagnosticKind,
};
use serde_json::Value;
use std::{fs, path::Path};

const CONFLICT_SOURCE: &str = "let w () = perform emit 7 let h () = w () let p () f !pure = f () let a = p let q = a () let main () = q h";
const CONFLICT_PRELUDE: &str = "operation emit : i32 -> unit !{output}";
const BEGINNER_UNBOUND: &str = "let square = x * x\nlet main () = ()";
const BEGINNER_NOT_CALLABLE: &str = "let square x = x * x\nlet main () = square 2 3";
const BEGINNER_MISMATCH: &str = "let double x = x * 2\nlet main () = double ()";
const BEGINNER_SYNTAX: &str = "let main () = 1 + )";

fn fixture(name: &str, report: &Report<'_>, sources: &[Source<'_>], limits: Limits) {
    let human = render_human(report, sources, limits).unwrap();
    let detailed = human_detailed(report, sources, limits).unwrap();
    let json = glia_diagnostic::json(report, sources, limits).unwrap();
    check_fixture(&format!("{name}.human"), &human.bytes, human.truncated);
    check_fixture(
        &format!("{name}.detailed.human"),
        &detailed.bytes,
        detailed.truncated,
    );
    check_fixture(&format!("{name}.json"), &json.bytes, json.truncated);
}

fn check_fixture(file: &str, actual: &[u8], truncated: bool) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(file);
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected = fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert_eq!(
        String::from_utf8_lossy(actual),
        String::from_utf8_lossy(&expected),
        "{file}"
    );
    assert!(!truncated, "{file} unexpectedly used bounded fallback");
}

fn check(source: &str, revision: u32) -> CheckFailure {
    let mut work = 1 << 20;
    analyze(source, revision, &mut work)
        .err()
        .expect("expected failure")
}

fn conflict() -> CheckFailure {
    let mut work = 1 << 20;
    analyze_with_prelude(
        CONFLICT_SOURCE,
        1,
        Prelude {
            source: CONFLICT_PRELUDE,
            revision: 2,
                    contracts: &[],
        },
        &mut work,
    )
    .err()
    .expect("expected failure")
}

fn parsed(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn fixtures_cover_source_errors_unsupported_limits_and_interruption() {
    let mismatch = check("let main () = 1", 4);
    let observation = mismatch.observation();
    assert_eq!(
        (observation.stage, observation.class),
        (Stage::Check, Class::SourceError)
    );
    assert!(matches!(
        observation.detail,
        Detail::Mismatch {
            expected: Constructor::Unit,
            actual: Constructor::I32,
            ..
        }
    ));
    fixture(
        "source_mismatch",
        &Report::Compiler(observation),
        &[Source::new(4, "let main () = 1")],
        Limits::default(),
    );

    let parse_source = "let main () = let label = \"plain\" in\r\n\tlabel + \"e\u{301}é\" )\r\n";
    let parse = check(parse_source, 7);
    fixture(
        "source_parse",
        &Report::Compiler(parse.observation()),
        &[Source::new(7, parse_source)],
        Limits::default(),
    );

    let unsupported = check("let main () = Pair::first (1, 2)", 8);
    fixture(
        "unsupported",
        &Report::Compiler(unsupported.observation()),
        &[Source::new(8, "let main () = Pair::first (1, 2)")],
        Limits::default(),
    );

    let mut work = 0;
    let limit = analyze("let main () = ()", 9, &mut work)
        .err()
        .expect("expected failure");
    fixture(
        "limit",
        &Report::Compiler(limit.observation()),
        &[],
        Limits::default(),
    );

    fixture(
        "interrupted",
        &Report::Interrupted {
            stage: Some(Stage::Emission),
            primary: None,
        },
        &[],
        Limits::default(),
    );

    fixture(
        "conflict",
        &Report::Compiler(conflict().observation()),
        &[
            Source::new(1, CONFLICT_SOURCE),
            Source::new(2, CONFLICT_PRELUDE),
        ],
        Limits::default(),
    );
}

#[test]
fn fixture_corpus_is_consistent_terminal_safe_and_progressive() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut json_files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    json_files.sort();
    assert!(!json_files.is_empty());

    for json_path in json_files {
        let name = json_path.file_stem().unwrap().to_str().unwrap();
        let json_bytes = fs::read(&json_path).unwrap();
        let value = parsed(&json_bytes);
        assert_eq!(value["schema"], SCHEMA, "{name}");
        assert_eq!(value["severity"], "error", "{name}");
        assert_eq!(value["truncated"], false, "{name}");
        assert!(
            value["code"].as_str().is_some_and(|code| !code.is_empty()),
            "{name}"
        );
        assert!(
            [
                "source_rejected",
                "unsupported",
                "resource_limit",
                "invalid_handle",
                "inconsistent_analysis",
                "invalid_plan",
                "interrupted"
            ]
            .contains(&value["class"].as_str().unwrap()),
            "{name}"
        );
        assert!(
            value["stage"].is_null()
                || ["parse", "check", "ir", "specialization", "emission"]
                    .contains(&value["stage"].as_str().unwrap()),
            "{name}"
        );

        let brief = fs::read_to_string(dir.join(format!("{name}.human"))).unwrap();
        let detailed = fs::read_to_string(dir.join(format!("{name}.detailed.human"))).unwrap();
        let json_raw = String::from_utf8(json_bytes.clone()).unwrap();
        for text in [&brief, &detailed, &json_raw] {
            assert!(!text.contains('\u{1b}'), "{name}: raw ESC");
            for forbidden in [
                '\u{061c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}', '\u{202a}', '\u{202b}',
                '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
                '\u{feff}', '\u{7f}', '\u{85}',
            ] {
                assert!(!text.contains(forbidden), "{name}: raw {forbidden:?}");
            }
            let markers = text.matches("[diagnostic output truncated]").count()
                + text.matches("[truncated]").count();
            assert!(markers <= 1, "{name}: {markers} truncation markers");
        }

        for internal in ["primary:", "related[", "bytes ", "stage ", "note:"] {
            assert!(
                !brief.contains(internal),
                "{name}: Brief leaked {internal:?}"
            );
        }
        if value["code"].as_str() != Some("interrupted") {
            assert!(!brief.contains(value["code"].as_str().unwrap()), "{name}");
            assert!(
                !brief.contains(value["class"].as_str().unwrap()),
                "{name}: Brief leaked class"
            );
        }

        if let Some(explanation) = value["explanation"].as_str() {
            assert!(
                detailed.contains(&format!("explanation: {explanation}")),
                "{name}: Detailed lost explanation"
            );
        }
        if let Some(action) = value["action"].as_str() {
            assert!(
                detailed.contains(&format!("action: {action}")),
                "{name}: Detailed lost action"
            );
        }
        let unavailable = value["unavailable"].as_array().unwrap();
        assert_eq!(
            detailed
                .lines()
                .filter(|line| line.starts_with("note: "))
                .count(),
            unavailable.len(),
            "{name}: Detailed missing-evidence notes"
        );

        if let Some(primary) = value["primary"].as_object() {
            let revision = primary["revision"].as_u64().unwrap();
            let start = primary["bytes"]["start"].as_u64().unwrap();
            let end = primary["bytes"]["end"].as_u64().unwrap();
            assert!(
                detailed.contains(&format!("revision {revision}, bytes {start}..{end}")),
                "{name}: Detailed lost primary origin"
            );
            match primary["source"].as_str().unwrap() {
                "available" => {}
                "unavailable" | "revision_mismatch" => {
                    assert!(
                        brief.contains(&format!("source code for revision {revision}")),
                        "{name}: Brief lost source warning"
                    );
                }
                other => panic!("{name}: unexpected source status {other}"),
            }
        }
        if name == "revision_mismatch" {
            for text in [&brief, &detailed, &json_raw] {
                assert!(!text.contains("newer source"), "{name}");
            }
        }
    }
}

#[test]
fn parse_fixture_keeps_utf8_tabs_combining_and_crlf_display_safe() {
    let parse_source = "let main () = let label = \"plain\" in\r\n\tlabel + \"e\u{301}é\" )\r\n";
    let failure = check(parse_source, 7);
    let rendered = human_observation(
        failure.observation(),
        &[Source::new(7, parse_source)],
        Limits {
            max_excerpt_columns: 40,
            ..Limits::default()
        },
    )
    .unwrap();
    let text = std::str::from_utf8(&rendered.bytes).unwrap();
    assert!(!text.contains('\r'));
    assert!(text.contains("e\u{301}é"), "{text}");
    assert!(text.contains("    label + \"e\u{301}é\" )"), "{text}");
    assert!(text.contains("line 2, column "), "{text}");
    let json = parsed(
        &json_observation(
            failure.observation(),
            &[Source::new(7, parse_source)],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    let excerpt = &json["primary"]["excerpt"][0];
    assert_eq!(excerpt["line"], 2);
    assert_eq!(excerpt["text"], "    label + \"e\u{301}é\" )");
    assert_eq!(excerpt["clipped"], false);
    let start = excerpt["highlight"]["start"].as_u64().unwrap() as usize;
    let end = excerpt["highlight"]["end"].as_u64().unwrap() as usize;
    assert_eq!((start, end), (17, 18));
    assert!(end <= excerpt["text"].as_str().unwrap().chars().count() + 1);
    let marker_line = text.lines().find(|line| line.contains('^')).unwrap();
    let (_, marker) = marker_line.split_once(" | ").unwrap();
    assert_eq!(marker.find('^').unwrap(), 17);
}

#[test]
fn long_lines_and_tiny_limits_are_bounded_and_machine_readable() {
    let source = format!("let main () = {}){}", " ".repeat(2500), " ".repeat(2500));
    let failure = check(&source, 1);
    let limits = Limits {
        max_excerpt_columns: 30,
        ..Limits::default()
    };
    let report = Report::Compiler(failure.observation());
    let human = render_human(&report, &[Source::new(1, &source)], limits).unwrap();
    let text = std::str::from_utf8(&human.bytes).unwrap();
    for line in text.lines().filter(|line| line.contains(" | ")) {
        let (_, body) = line.split_once(" | ").unwrap();
        assert!(
            body.chars().count() <= 36,
            "{} chars: {line:?}",
            body.chars().count()
        );
    }
    let json = parsed(
        &json_observation(failure.observation(), &[Source::new(1, &source)], limits)
            .unwrap()
            .bytes,
    );
    let excerpt = &json["primary"]["excerpt"][0];
    assert_eq!(excerpt["clipped"], true);
    assert!(excerpt["text"].as_str().unwrap().starts_with("..."));
    assert!(excerpt["text"].as_str().unwrap().ends_with("..."));
    assert_eq!(json["primary"]["source"], "available");

    let conflict_failure = conflict();
    let report = Report::Compiler(conflict_failure.observation());
    let sources = [
        Source::new(1, CONFLICT_SOURCE),
        Source::new(2, CONFLICT_PRELUDE),
    ];
    let small = Limits {
        max_output_bytes: 220,
        ..Limits::default()
    };
    let human = render_human(&report, &sources, small).unwrap();
    assert!(human.truncated);
    assert!(human.bytes.len() <= small.max_output_bytes);
    assert!(std::str::from_utf8(&human.bytes)
        .unwrap()
        .contains("truncated"));
    let json = render_json(&report, &sources, small).unwrap();
    assert!(json.truncated);
    assert!(json.bytes.len() <= small.max_output_bytes);
    let value = parsed(&json.bytes);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["code"], "check.effect_conflict");

    let tiny = Limits {
        max_output_bytes: 2,
        ..Limits::default()
    };
    assert!(render_human(&report, &sources, tiny).is_err());
    assert!(render_json(&report, &sources, tiny).is_err());
}

#[test]
fn source_revision_mismatch_and_invalid_spans_never_slice_newer_source() {
    let failure = CheckFailure::Unsupported(Origin {
        source: 1,
        span: 4..8,
    });
    let stale = Report::Compiler(failure.observation());
    let newer = [Source::new(2, "secret newer source text")];
    let text = std::str::from_utf8(
        &render_human(&stale, &newer, Limits::default())
            .unwrap()
            .bytes,
    )
    .unwrap()
    .to_owned();
    assert!(text.contains("source revision mismatch"), "{text}");
    assert!(!text.contains("secret"), "{text}");
    let json = parsed(
        &render_json(&stale, &newer, Limits::default())
            .unwrap()
            .bytes,
    );
    assert_eq!(json["primary"]["source"], "revision_mismatch");
    assert_eq!(json["primary"]["excerpt"].as_array().unwrap().len(), 0);
    assert_eq!(json["primary"]["revision"], 1);

    let missing = parsed(&render_json(&stale, &[], Limits::default()).unwrap().bytes);
    assert_eq!(missing["primary"]["source"], "unavailable");

    let multibyte = [Source::new(2, "é")];
    let boundary = CheckFailure::Unsupported(Origin {
        source: 2,
        span: 1..2,
    });
    let json = parsed(
        &render_json(
            &Report::Compiler(boundary.observation()),
            &multibyte,
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["primary"]["source"], "invalid_span");
    assert_eq!(json["primary"]["excerpt"].as_array().unwrap().len(), 0);

    let reversed = CheckFailure::Unsupported(Origin {
        source: 2,
        span: std::ops::Range { start: 2, end: 1 },
    });
    let json = parsed(
        &render_json(
            &Report::Compiler(reversed.observation()),
            &multibyte,
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["primary"]["source"], "invalid_span");
}

#[test]
fn revision_bound_prelude_and_scan_limits_are_explicit() {
    let mut work = 4096;
    let failure = analyze_with_prelude(
        "let main () = ()",
        1,
        Prelude {
            source: "operation X",
            revision: 91,
                    contracts: &[],
        },
        &mut work,
    )
    .err()
    .expect("expected failure");
    let observation = failure.observation();
    assert_eq!(observation.primary.as_ref().unwrap().source, 91);
    let stderr = human_observation(
        observation,
        &[
            Source::new(1, "let main () = ()"),
            Source::new(91, "operation X"),
        ],
        Limits::default(),
    )
    .unwrap();
    let text = std::str::from_utf8(&stderr.bytes).unwrap();
    assert!(text.contains("revision 91"), "{text}");
    assert!(text.contains("operation X"), "{text}");

    let failure = check("let main () = 1", 4);
    let scan = Limits {
        max_scan_bytes: 3,
        ..Limits::default()
    };
    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &[Source::new(4, "let main () = 1")],
            scan,
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["primary"]["source"], "scan_limit");
    assert_eq!(json["primary"]["excerpt"].as_array().unwrap().len(), 0);
    let human = render_human(
        &Report::Compiler(failure.observation()),
        &[Source::new(4, "let main () = 1")],
        scan,
    )
    .unwrap();
    assert!(std::str::from_utf8(&human.bytes)
        .unwrap()
        .contains("source scanning stopped at the diagnostic limit"));

    let too_large = Limits {
        max_source_bytes: 4,
        ..Limits::default()
    };
    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &[Source::new(4, "let main () = 1")],
            too_large,
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["primary"]["source"], "source_too_large");
}

#[test]
fn conflict_exposes_label_operation_pin_instances_and_proof_truncation() {
    let failure = conflict();
    let mut work = 1 << 20;
    let full = analyze_with_prelude(
        CONFLICT_SOURCE,
        1,
        Prelude {
            source: CONFLICT_PRELUDE,
            revision: 2,
                    contracts: &[],
        },
        &mut work,
    )
    .err()
    .expect("expected failure");
    let json = parsed(
        &render_json(
            &Report::Compiler(full.observation()),
            &[
                Source::new(1, CONFLICT_SOURCE),
                Source::new(2, CONFLICT_PRELUDE),
            ],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["schema"], SCHEMA);
    assert_eq!(json["code"], "check.effect_conflict");
    assert_eq!(json["severity"], "error");
    assert_eq!(json["class"], "source_rejected");
    assert_eq!(json["stage"], "check");
    let effect = &json["effect"];
    assert_eq!(effect["label"], "output");
    assert_eq!(effect["argument"], Value::Null);
    assert_eq!(
        &CONFLICT_SOURCE[effect["required_operation"]["bytes"]["start"]
            .as_u64()
            .unwrap() as usize
            ..effect["required_operation"]["bytes"]["end"]
                .as_u64()
                .unwrap() as usize],
        "perform emit 7"
    );
    assert_eq!(effect["pin"]["multiple"], false);
    assert_eq!(effect["proof_truncated"], false);
    let pin_replay = &effect["pin"]["replay"];
    assert!(pin_replay["instance"].as_u64().is_some());
    assert_eq!(
        &CONFLICT_SOURCE[pin_replay["usage"]["bytes"]["start"].as_u64().unwrap() as usize
            ..pin_replay["usage"]["bytes"]["end"].as_u64().unwrap() as usize],
        "a"
    );
    assert!(!effect["steps"].as_array().unwrap().is_empty());

    let CheckFailure::Conflict(mut proof) = failure else {
        panic!("expected conflict")
    };
    proof.absence.truncate(1);
    proof.truncated = true;
    proof.absence[0].replay = None;
    if let Some(pin) = proof.absence[0].pin.as_mut() {
        pin.replay = None;
    }
    let truncated = CheckFailure::Conflict(proof);
    let report = Report::Compiler(truncated.observation());
    let brief = render_human(
        &report,
        &[
            Source::new(1, CONFLICT_SOURCE),
            Source::new(2, CONFLICT_PRELUDE),
        ],
        Limits::default(),
    )
    .unwrap();
    let brief = std::str::from_utf8(&brief.bytes).unwrap();
    assert!(
        brief.contains("warning: the compiler truncated the supporting proof"),
        "{brief}"
    );
    assert!(!brief.contains("proof step"), "{brief}");
    assert!(!brief.contains("unavailable"), "{brief}");
    let json = parsed(
        &render_json(
            &report,
            &[
                Source::new(1, CONFLICT_SOURCE),
                Source::new(2, CONFLICT_PRELUDE),
            ],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["effect"]["proof_truncated"], true);
    let missing = json["unavailable"].as_array().unwrap();
    assert!(missing.iter().any(|v| v == "proof_steps"));
    assert!(missing.iter().any(|v| v == "step_replay"));
    assert!(missing.iter().any(|v| v == "pin_replay"));
    assert_eq!(json["effect"]["steps"].as_array().unwrap().len(), 1);
    assert_eq!(json["effect"]["steps"][0]["replay"], Value::Null);
    assert_eq!(json["effect"]["pin"]["replay"], Value::Null);
}

#[test]
fn missing_optional_detail_and_interruption_are_not_invented() {
    let parse = CheckFailure::Parse {
        revision: 3,
        diagnostic: Diagnostic {
            kind: DiagnosticKind::Syntax,
            span: 4..4,
            line: 1,
            column: 5,
            expected: "operand",
            found: None,
        },
    };
    let json = parsed(
        &render_json(
            &Report::Compiler(parse.observation()),
            &[Source::new(3, "let x")],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["parse"]["kind"], "syntax");
    assert_eq!(json["parse"]["found"], Value::Null);
    assert_eq!(json["unavailable"], serde_json::json!(["token_excerpt"]));
    assert!(!json["message"].as_str().unwrap().contains("end of input"));

    let not_callable = CheckFailure::NotCallable {
        site: Origin {
            source: 1,
            span: 0..3,
        },
        actual: Constructor::Pair,
    };
    let json = parsed(
        &render_json(
            &Report::Compiler(not_callable.observation()),
            &[Source::new(1, "abc")],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["code"], "check.not_callable");
    assert_eq!(json["expected"], "function");
    assert_eq!(json["actual"], "pair");
    let missing = json["unavailable"].as_array().unwrap();
    assert!(missing.iter().any(|v| v == "argument_type"));
    assert!(missing.iter().any(|v| v == "component_types"));
    assert!(missing.iter().any(|v| v == "refinement_history"));

    let unresolved = CheckFailure::Unresolved(Origin {
        source: 1,
        span: 0..1,
    });
    let json = parsed(
        &render_json(
            &Report::Compiler(unresolved.observation()),
            &[Source::new(1, "x")],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["unavailable"], serde_json::json!(["lookup_namespace"]));

    let invalid_plan = CommandFailure::Emission(EmitFailure::InvalidPlan { action: 37 });
    let json = parsed(
        &render_json(
            &Report::Compiler(invalid_plan.observation()),
            &[],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["code"], "emission.invalid_plan");
    assert_eq!(json["class"], "invalid_plan");
    assert_eq!(json["stage"], "emission");
    assert_eq!(json["primary"], Value::Null);
    assert_eq!(json["invalid_plan_action"], 37);
    assert_eq!(json["unavailable"], serde_json::json!(["source_site"]));

    let interrupted_with_site = Report::Interrupted {
        stage: Some(Stage::Emission),
        primary: Some(Origin {
            source: 1,
            span: 0..3,
        }),
    };
    let json = parsed(
        &render_json(
            &interrupted_with_site,
            &[Source::new(1, "let main () = ()")],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["code"], "interrupted");
    assert_eq!(json["class"], "interrupted");
    assert_eq!(json["stage"], "emission");
    assert_eq!(json["primary"]["source"], "available");
    let unknown_stage = parsed(
        &render_json(
            &Report::Interrupted {
                stage: None,
                primary: None,
            },
            &[],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(
        unknown_stage["unavailable"],
        serde_json::json!(["stage", "source_site"])
    );
}

#[test]
fn command_stage_classes_and_codes_remain_distinct() {
    for (failure, stage, class, code) in [
        (
            CommandFailure::Ir(IrFailure::Unsupported(Origin {
                source: 0,
                span: 0..1,
            })),
            Stage::Ir,
            Class::Unsupported,
            "ir.unsupported",
        ),
        (
            CommandFailure::Ir(IrFailure::InconsistentAnalysis(Origin {
                source: 0,
                span: 0..1,
            })),
            Stage::Ir,
            Class::InconsistentAnalysis,
            "ir.inconsistent_analysis",
        ),
        (
            CommandFailure::Ir(IrFailure::WorkLimit),
            Stage::Ir,
            Class::Resource,
            "ir.work_limit",
        ),
        (
            CommandFailure::Specialization(SpecializationFailure::BodyLimit),
            Stage::Specialization,
            Class::Resource,
            "specialization.body_limit",
        ),
        (
            CommandFailure::Emission(EmitFailure::OutputLimit),
            Stage::Emission,
            Class::Resource,
            "emission.output_limit",
        ),
        (
            CommandFailure::Specialization(SpecializationFailure::InconsistentAnalysis),
            Stage::Specialization,
            Class::InconsistentAnalysis,
            "specialization.inconsistent_analysis",
        ),
    ] {
        let observation = failure.observation();
        assert_eq!((observation.stage, observation.class), (stage, class));
        let json = parsed(
            &render_json(&Report::Compiler(observation), &[], Limits::default())
                .unwrap()
                .bytes,
        );
        assert_eq!(json["code"], code);
    }
}

#[test]
fn multiline_spans_and_terminal_controls_are_bounded() {
    let source = "line one\nline two\nline three\nline four\n";
    let failure = CheckFailure::Unsupported(Origin {
        source: 1,
        span: 0..20,
    });
    let limits = Limits {
        max_excerpt_lines: 2,
        ..Limits::default()
    };
    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &[Source::new(1, source)],
            limits,
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["primary"]["excerpt_truncated"], true);
    let excerpt = json["primary"]["excerpt"].as_array().unwrap();
    assert_eq!(excerpt.len(), 2);
    assert_eq!(excerpt[0]["line"], 1);
    assert_eq!(excerpt[1]["line"], 2);
    let human = render_human(
        &Report::Compiler(failure.observation()),
        &[Source::new(1, source)],
        limits,
    )
    .unwrap();
    let text = std::str::from_utf8(&human.bytes).unwrap();
    assert!(text.contains("source excerpt continues beyond line limit"));

    let control_source = "a\u{1b}[31mb";
    let control = CheckFailure::Unsupported(Origin {
        source: 1,
        span: 0..control_source.len(),
    });
    let human = render_human(
        &Report::Compiler(control.observation()),
        &[Source::new(1, control_source)],
        Limits::default(),
    )
    .unwrap();
    let text = std::str::from_utf8(&human.bytes).unwrap();
    assert!(!text.contains('\u{1b}'));
    assert!(text.contains("\\u{1b}[31mb"), "{text}");
    let json = parsed(
        &render_json(
            &Report::Compiler(control.observation()),
            &[Source::new(1, control_source)],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert!(json["primary"]["excerpt"][0]["text"]
        .as_str()
        .unwrap()
        .contains("\\u{1b}"));
}

#[test]
fn parse_limits_and_label_arguments_stay_distinct() {
    let parse_limit = CheckFailure::Parse {
        revision: 1,
        diagnostic: Diagnostic {
            kind: DiagnosticKind::SourceLimit,
            span: 0..0,
            line: 1,
            column: 1,
            expected: "source",
            found: None,
        },
    };
    let observation = parse_limit.observation();
    assert_eq!(
        (observation.stage, observation.class),
        (Stage::Parse, Class::Resource)
    );
    let json = parsed(
        &render_json(&Report::Compiler(observation), &[], Limits::default())
            .unwrap()
            .bytes,
    );
    assert_eq!(json["code"], "parse.source_limit");
    assert_eq!(json["class"], "resource_limit");

    let source = "let main () !pure = perform send ()";
    let prelude = "operation send : unit -> unit !{fail(WriteError)}";
    let mut work = 4096;
    let failure = analyze_with_prelude(
        source,
        1,
        Prelude {
            source: prelude,
            revision: 9,
                    contracts: &[],
        },
        &mut work,
    )
    .err()
    .expect("expected effect conflict");
    let observation = failure.observation();
    let human = render_human(
        &Report::Compiler(observation),
        &[Source::new(1, source), Source::new(9, prelude)],
        Limits::default(),
    )
    .unwrap();
    let text = std::str::from_utf8(&human.bytes).unwrap();
    assert!(
        text.contains(
            "this call can perform the effect `fail(WriteError)`, but the function is marked `!pure`"
        ),
        "{text}"
    );
    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &[Source::new(1, source), Source::new(9, prelude)],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["effect"]["label"], "fail");
    assert_eq!(json["effect"]["argument"], "WriteError");
}

#[test]
fn beginner_mistakes_have_evidence_backed_brief_and_detailed_presentations() {
    let syntax = check(BEGINNER_SYNTAX, 14);
    assert!(matches!(
        syntax.observation().detail,
        Detail::Parse(diagnostic) if diagnostic.kind == DiagnosticKind::Syntax
    ));
    fixture(
        "beginner_syntax",
        &Report::Compiler(syntax.observation()),
        &[Source::new(14, BEGINNER_SYNTAX)],
        Limits::default(),
    );

    let unbound = check(BEGINNER_UNBOUND, 11);
    assert!(matches!(unbound.observation().detail, Detail::Unresolved));
    fixture(
        "beginner_unbound",
        &Report::Compiler(unbound.observation()),
        &[Source::new(11, BEGINNER_UNBOUND)],
        Limits::default(),
    );

    let not_callable = check(BEGINNER_NOT_CALLABLE, 12);
    assert!(matches!(
        not_callable.observation().detail,
        Detail::NotCallable {
            actual: Constructor::I32,
            ..
        }
    ));
    fixture(
        "beginner_not_callable",
        &Report::Compiler(not_callable.observation()),
        &[Source::new(12, BEGINNER_NOT_CALLABLE)],
        Limits::default(),
    );

    let mismatch = check(BEGINNER_MISMATCH, 13);
    assert!(matches!(
        mismatch.observation().detail,
        Detail::Mismatch {
            expected: Constructor::I32,
            actual: Constructor::Unit,
            ..
        }
    ));
    fixture(
        "beginner_mismatch",
        &Report::Compiler(mismatch.observation()),
        &[Source::new(13, BEGINNER_MISMATCH)],
        Limits::default(),
    );
}

#[test]
fn unicode_display_geometry_preserves_bytes_and_scalar_coordinates() {
    assert_eq!(geometry::text_width("a"), 1);
    assert_eq!(geometry::text_width("界"), 2);
    assert_eq!(geometry::text_width("e\u{301}"), 1);
    assert_eq!(geometry::text_width("😀"), 2);
    assert_eq!(geometry::text_width("👍🏽"), 2);
    assert_eq!(geometry::text_width("🇺🇳"), 2);
    assert_eq!(geometry::text_width("a\tb"), 5);
    let family = "👩‍👩‍👧‍👦";
    assert_eq!(geometry::text_width(family), 2);

    let source = "界\t😀e\u{301}x";
    let x_start = source.find('x').unwrap();
    let failure = CheckFailure::Unsupported(Origin {
        source: 1,
        span: x_start..x_start + 1,
    });
    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &[Source::new(1, source)],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["primary"]["bytes"]["start"], x_start);
    assert_eq!(json["primary"]["bytes"]["end"], x_start + 1);
    assert_eq!(
        json["primary"]["column"],
        source[..x_start].chars().count() + 1
    );
    let excerpt = &json["primary"]["excerpt"][0];
    assert_eq!(excerpt["text"], "界  😀e\u{301}x");
    let display_start = geometry::text_width(&source[..x_start]);
    assert_eq!(excerpt["highlight"]["start"], display_start);
    assert_eq!(excerpt["highlight"]["end"], display_start + 1);

    let span_start = source.find('界').unwrap();
    let wide = CheckFailure::Unsupported(Origin {
        source: 1,
        span: span_start..x_start,
    });
    let json = parsed(
        &render_json(
            &Report::Compiler(wide.observation()),
            &[Source::new(1, source)],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    let excerpt = &json["primary"]["excerpt"][0];
    assert_eq!(excerpt["highlight"]["start"], 0);
    assert_eq!(excerpt["highlight"]["end"], 7);
    let human = render_human(
        &Report::Compiler(wide.observation()),
        &[Source::new(1, source)],
        Limits::default(),
    )
    .unwrap();
    let human = std::str::from_utf8(&human.bytes).unwrap();
    let marker = human.lines().find(|line| line.contains('^')).unwrap();
    assert!(marker.ends_with("^^^^^^^"), "{marker:?}");

    let long = format!(
        "let main () = {}{}){}",
        "界".repeat(100),
        "😀".repeat(20),
        "!".repeat(100)
    );
    let close = long.find(')').unwrap();
    let clipped_failure = CheckFailure::Unsupported(Origin {
        source: 1,
        span: close..close + 1,
    });
    let json = parsed(
        &render_json(
            &Report::Compiler(clipped_failure.observation()),
            &[Source::new(1, &long)],
            Limits {
                max_excerpt_columns: 30,
                ..Limits::default()
            },
        )
        .unwrap()
        .bytes,
    );
    let excerpt = &json["primary"]["excerpt"][0];
    let text = excerpt["text"].as_str().unwrap();
    assert_eq!(excerpt["clipped"], true);
    assert!(text.starts_with("..."));
    assert!(text.ends_with("..."));
    assert!(geometry::text_width(text) <= 30);
    assert!(text.contains(')'));
    let close = text.find(')').unwrap();
    let close_column = geometry::text_width(&text[..close]);
    let start = excerpt["highlight"]["start"].as_u64().unwrap() as usize;
    let end = excerpt["highlight"]["end"].as_u64().unwrap() as usize;
    assert!(start <= close_column && close_column < end);
}

#[test]
fn brief_disclosure_keeps_complete_evidence_in_detailed_and_json_views() {
    let failure = conflict();
    let sources = [
        Source::new(1, CONFLICT_SOURCE),
        Source::new(2, CONFLICT_PRELUDE),
    ];
    let brief = render_human(
        &Report::Compiler(failure.observation()),
        &sources,
        Limits::default(),
    )
    .unwrap();
    let detailed = human_detailed(
        &Report::Compiler(failure.observation()),
        &sources,
        Limits::default(),
    )
    .unwrap();
    let brief = std::str::from_utf8(&brief.bytes).unwrap();
    let detailed = std::str::from_utf8(&detailed.bytes).unwrap();
    assert!(
        brief.len() * 3 < detailed.len(),
        "{} {}",
        brief.len(),
        detailed.len()
    );
    assert!(brief.starts_with(
        "error: this call can perform the effect `output`, but the function is marked `!pure`"
    ));
    assert!(brief.contains("--> source revision 1, line 1, column 106"));
    assert_eq!(brief.matches(CONFLICT_SOURCE).count(), 1);
    assert!(brief.contains("produces `output`"));
    assert!(brief.contains("`!pure` restriction"));
    assert!(brief.contains("conflicting use"));
    assert!(brief.contains("= help: Remove the effectful call"));
    for forbidden in [
        "primary:",
        "related[",
        "bytes ",
        "stage ",
        "source_rejected",
        "check.effect_conflict",
        "proof step",
        "replay link",
        "note:",
        "unavailable",
    ] {
        assert!(
            !brief.contains(forbidden),
            "Brief leaked {forbidden:?}: {brief}"
        );
    }
    assert!(!brief.contains("related[proof_step[0]]:"));
    assert!(detailed.contains("related[proof_step[0]]:"));
    assert!(detailed.contains("related[proof_step[5]]:"));
    assert!(detailed.contains("replay.instance:"));
    assert!(detailed.contains("explanation:"));
    assert!(detailed.contains("action:"));

    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &sources,
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    assert_eq!(json["effect"]["steps"].as_array().unwrap().len(), 6);
    assert!(json["explanation"].is_string());
    assert!(json["action"].is_string());
    assert!(json["effect"]["pin"]["replay"].is_object());
}

#[test]
fn fixtures_cover_unavailable_sources_incomplete_input_and_unicode_multiline() {
    const INCOMPLETE: &str = "let main () =";
    let incomplete = CheckFailure::Parse {
        revision: 5,
        diagnostic: Diagnostic {
            kind: DiagnosticKind::Syntax,
            span: INCOMPLETE.len()..INCOMPLETE.len(),
            line: 1,
            column: INCOMPLETE.chars().count() + 1,
            expected: "an expression",
            found: None,
        },
    };
    fixture(
        "incomplete_input",
        &Report::Compiler(incomplete.observation()),
        &[Source::new(5, INCOMPLETE)],
        Limits::default(),
    );

    let unresolved = CheckFailure::Unresolved(Origin {
        source: 6,
        span: 0..1,
    });
    fixture(
        "source_unavailable",
        &Report::Compiler(unresolved.observation()),
        &[],
        Limits::default(),
    );

    let newer_revision = CheckFailure::Unresolved(Origin {
        source: 7,
        span: 0..1,
    });
    fixture(
        "revision_mismatch",
        &Report::Compiler(newer_revision.observation()),
        &[Source::new(8, "newer source that must never be excerpted")],
        Limits::default(),
    );

    const UNICODE_MULTILINE: &str = "let α = \"👩‍👩‍👧‍👦\"\nlet 界 = 1\tlet main () = α + 界\nlet β = 2";
    let unsupported = CheckFailure::Unsupported(Origin {
        source: 9,
        span: 0..UNICODE_MULTILINE.len(),
    });
    fixture(
        "unicode_multiline",
        &Report::Compiler(unsupported.observation()),
        &[Source::new(9, UNICODE_MULTILINE)],
        Limits {
            max_excerpt_lines: 2,
            max_excerpt_columns: 40,
            ..Limits::default()
        },
    );
}

#[test]
fn human_output_fallback_does_not_split_grapheme_clusters() {
    // An emoji modifier stays in one grapheme cluster. Rust's string Debug
    // rendering preserves both scalars, unlike a ZWJ sequence.
    let family = "👍🏽";
    let failure = CheckFailure::Parse {
        revision: 1,
        diagnostic: Diagnostic {
            kind: DiagnosticKind::Syntax,
            span: 0..0,
            line: 1,
            column: 1,
            expected: "token",
            found: Some(family.to_string()),
        },
    };
    let report = Report::Compiler(failure.observation());
    let full = render_human(&report, &[], Limits::default()).unwrap();
    let full_text = std::str::from_utf8(&full.bytes).unwrap();
    let at = full_text.find(family).expect("family in brief title");
    let marker = "\n[diagnostic output truncated]\n";
    // Reserve the marker, then cut after the base emoji but before the
    // modifier: both scalars are valid UTF-8, but the cluster is one grapheme.
    let limit = marker.len() + at + 4;
    let rendered = render_human(
        &report,
        &[],
        Limits {
            max_output_bytes: limit,
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(rendered.truncated);
    assert!(rendered.bytes.ends_with(marker.as_bytes()));
    let body = &rendered.bytes[..rendered.bytes.len() - marker.len()];
    assert_eq!(body, &full.bytes[..at]);
}

#[test]
fn json_strings_escape_terminal_controls_like_human_output() {
    let found = "a\u{202e}\u{feff}\u{7f}\u{85}\u{200e}b";
    let failure = CheckFailure::Parse {
        revision: 1,
        diagnostic: Diagnostic {
            kind: DiagnosticKind::Syntax,
            span: 0..1,
            line: 1,
            column: 1,
            expected: "token",
            found: Some(found.to_string()),
        },
    };
    let report = Report::Compiler(failure.observation());
    let rendered = render_json(&report, &[], Limits::default()).unwrap();
    let raw = std::str::from_utf8(&rendered.bytes).unwrap();
    for forbidden in ['\u{202e}', '\u{feff}', '\u{7f}', '\u{85}', '\u{200e}'] {
        assert!(!raw.contains(forbidden), "raw {forbidden:?} leaked");
    }
    for expected in ["\\u202e", "\\ufeff", "\\u007f", "\\u0085", "\\u200e"] {
        assert!(raw.contains(expected), "{expected} missing");
    }
    let value = parsed(&rendered.bytes);
    assert_eq!(value["parse"]["found"], found);
}

#[test]
fn pattern_failure_codes_and_guidance_are_distinct() {
    for (failure, code, title, help) in [
        (
            CheckFailure::NonExhaustive(Origin {
                source: 1,
                span: 0..1,
            }),
            "check.non_exhaustive",
            "match does not cover every case",
            "Add the missing pattern arms so every possible value is covered.",
        ),
        (
            CheckFailure::RefutablePattern(Origin {
                source: 1,
                span: 0..1,
            }),
            "check.refutable_pattern",
            "use match for a pattern that can fail",
            "Use a match expression for refutable list, literal or constructor patterns.",
        ),
        (
            CheckFailure::DuplicateBinder(Origin {
                source: 1,
                span: 0..1,
            }),
            "check.duplicate_binder",
            "name bound twice in one pattern",
            "Rename or discard repeated pattern binders.",
        ),
    ] {
        let observation = failure.observation();
        assert_eq!(
            (observation.stage, observation.class),
            (Stage::Check, Class::SourceError)
        );
        let json = parsed(
            &render_json(&Report::Compiler(observation), &[], Limits::default())
                .unwrap()
                .bytes,
        );
        assert_eq!(json["code"], code);
        assert_eq!(json["class"], "source_rejected");
        let human_rendered = render_human(
            &Report::Compiler(failure.observation()),
            &[],
            Limits::default(),
        )
        .unwrap();
        let human = std::str::from_utf8(&human_rendered.bytes).unwrap();
        assert!(human.starts_with(&format!("error: {title}\n")), "{human}");
        assert!(human.contains(help), "{human}");
    }
}

#[test]
fn bidi_controls_and_bom_escape_as_ascii() {
    let source = "a\u{061C}\u{200E}\u{200F}\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}\u{2066}\u{2067}\u{2068}\u{2069}\u{FEFF}b";
    let expected = "a\\u{61c}\\u{200e}\\u{200f}\\u{202a}\\u{202b}\\u{202c}\\u{202d}\\u{202e}\\u{2066}\\u{2067}\\u{2068}\\u{2069}\\u{feff}b";
    let failure = CheckFailure::Unsupported(Origin {
        source: 1,
        span: 0..source.len(),
    });
    let human = render_human(
        &Report::Compiler(failure.observation()),
        &[Source::new(1, source)],
        Limits::default(),
    )
    .unwrap();
    let text = std::str::from_utf8(&human.bytes).unwrap();
    assert!(text.contains(expected), "{text}");
    for forbidden in source.chars().filter(|ch| *ch != 'a' && *ch != 'b') {
        assert!(!text.contains(forbidden), "raw {forbidden:?} leaked");
    }
    let json = parsed(
        &render_json(
            &Report::Compiler(failure.observation()),
            &[Source::new(1, source)],
            Limits::default(),
        )
        .unwrap()
        .bytes,
    );
    let excerpt = &json["primary"]["excerpt"][0];
    assert_eq!(excerpt["text"], expected);
    assert_eq!(excerpt["highlight"]["start"], 0);
    assert_eq!(excerpt["highlight"]["end"], geometry::text_width(expected));
}
