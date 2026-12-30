//! Exercise the real submission path with fresh FHS tables and unit handles.
//! No evaluator is required to observe checking, admission and publication.
use glia_frontend::{
    analysis::{
        session::{ImportRejected, Rejected, Session},
        Failure,
    },
    lookup::{library_sources, MODULE_LIMITS},
    parse_phrase,
    source::{resolve_phrase, FhsLibrary, Module, ModuleGeneration},
    types::{Constructor, DeclarationId, Error},
    Phrase,
};

const DATA: &str = "pub type item<'a> { Item 'a }
    let helper t = match t { case Item n -> n }
    pub let read = helper";
const SAVE: &str = "let saved = Data::Item 1";
const READ: &str = "Data::read saved";

struct Shell {
    files: tempfile::TempDir,
    session: Session<()>,
    revision: u32,
}

#[derive(Debug, PartialEq)]
struct Owner {
    name: String,
    generation: ModuleGeneration,
    declaration: Option<DeclarationId>,
    definitions: Vec<String>,
}

type Result = std::result::Result<Vec<Owner>, ImportRejected<()>>;

#[allow(
    clippy::result_large_err,
    reason = "assert the original typed rejection at the call site"
)]
impl Shell {
    fn new() -> Self {
        let s = Self {
            files: tempfile::tempdir().unwrap(),
            session: Session::default(),
            revision: 0,
        };
        s.write("Data", DATA);
        s
    }

    fn write(&self, name: &str, body: &str) {
        std::fs::write(self.files.path().join(format!("{name}.glia")), body).unwrap();
    }

    fn submit(&mut self, text: &str) -> Result {
        self.run(text, 1 << 22, None)
    }

    fn run(&mut self, text: &str, mut work: u32, stop: Option<Stop>) -> Result {
        self.revision += 1;
        let library = FhsLibrary::new(self.files.path().to_str().unwrap()).unwrap();
        let (mut sources, prelude) = library_sources().unwrap();
        // Force diagnostic slots to move independently of module generations.
        if self.revision.is_multiple_of(2) {
            sources.push_auxiliary("").unwrap();
        }
        let parsed = parse_phrase(text).unwrap();
        let resolved = resolve_phrase(&mut sources, &parsed, |name, limit| {
            library.load_within(name, limit)
        })
        .unwrap();
        let mut owners = Vec::new();
        let ticket = self.session.prepare_with_imports(
            &sources,
            &resolved,
            prelude.config(self.revision),
            prelude.contracts(),
            &mut work,
            |checked, _| {
                for a in checked.dependencies() {
                    let m = a.module_identity().unwrap();
                    assert_eq!(sources.text(m.slot()), Some(a.source()));
                    assert_eq!(m.slot(), a.origin_source());
                    owners.push(Owner {
                        name: m.name().into(),
                        generation: m.generation(),
                        declaration: a.type_declarations().first().map(|d| d.id),
                        definitions: a
                            .definitions()
                            .map(|(_, b)| a.source()[b.span.clone()].to_owned())
                            .collect(),
                    });
                }
                if matches!(stop, Some(Stop::Reject)) {
                    Err(())
                } else {
                    Ok(())
                }
            },
        )?;
        if !matches!(stop, Some(Stop::Cancel)) {
            let (_, evaluation) = ticket.begin_evaluation();
            if stop.is_none() {
                match parsed.root() {
                    Phrase::Definition(_) => {
                        evaluation.publish(()).unwrap();
                    }
                    Phrase::Types(_) => assert!(evaluation.publish_types()),
                    _ => (),
                }
            }
        }
        Ok(owners)
    }

    fn mismatch(&mut self, text: &str) {
        let error = self.submit(text).unwrap_err();
        assert!(
            matches!(error, ImportRejected::Submission(Rejected::Check(Failure::Mismatch {
            expected: Constructor::Nominal(a), actual: Constructor::Nominal(b), ..
        })) if a != b),
            "{text}: {error:?}"
        );
    }
}

enum Stop {
    Reject,
    Cancel,
    Interrupt,
}

#[test]
fn fresh_resolutions_share_owners_across_slots_aliases_and_unrelated_fhs_changes() {
    let mut s = Shell::new();
    let first = s.submit(SAVE).unwrap();
    assert_eq!(first[0].definitions, ["helper", "read"]);
    assert_eq!(s.submit("saved == Data::Item 1").unwrap(), first);
    assert_eq!(s.submit(READ).unwrap(), first);
    s.submit("let alias = Data::read").unwrap();
    s.submit("alias saved").unwrap();
    s.submit("let make = Data::Item").unwrap();
    s.submit("type holder { Hold Data::item<i32> }").unwrap();
    s.submit("Hold (make 1)").unwrap();
    assert!(matches!(
        s.submit("saved == Data::Item true"),
        Err(ImportRejected::Submission(Rejected::Check(
            Failure::Mismatch {
                expected: Constructor::I32,
                ..
            }
        )))
    ));
    let _old = std::mem::replace(&mut s.files, tempfile::tempdir().unwrap());
    s.write("Data", DATA);
    s.write("Another", "pub let unrelated = 1");
    assert_eq!(
        s.submit("let _ = Another::unrelated in Data::read saved")
            .unwrap()[1],
        first[0]
    );
    assert_ne!(
        Shell::new().submit(SAVE).unwrap()[0].declaration,
        first[0].declaration
    );
}

#[test]
fn replacement_isolated_even_with_identical_layout_and_restoration_reuses_owner() {
    let mut s = Shell::new();
    let first = s.submit(SAVE).unwrap();
    s.write("Data", &format!("{DATA} "));
    s.mismatch(READ);
    let next = s.submit("let other = Data::Item 1").unwrap();
    assert_ne!(first, next);
    s.mismatch("saved == other");
    s.submit("saved == saved").unwrap();
    assert_eq!(s.submit("Data::read other").unwrap(), next);
    s.write("Data", DATA);
    s.mismatch("Data::read other");
    assert_eq!(s.submit(READ).unwrap(), first);
    s.write("Twin", DATA);
    s.mismatch("Twin::read saved");
    std::fs::remove_file(s.files.path().join("Data.glia")).unwrap();
    assert!(s.submit(READ).is_err());
    s.submit("saved == saved").unwrap();
}

#[test]
fn diamond_tracks_exact_dependency_generations_including_value_only_leaves() {
    let mut s = Shell::new();
    s.write("Leaf", "pub let k = 1");
    s.write("Base", "pub let k = Leaf::k");
    s.write("Data", &format!("{DATA} pub let k = Base::k"));
    s.write("Left", "pub let make x = Data::Item x");
    s.write("Right", "pub let read = Data::read");
    let diamond = "Right::read (Left::make 1)";
    let first = s.submit(diamond).unwrap();
    assert_eq!(
        first.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
        ["Leaf", "Base", "Data", "Left", "Right"]
    );
    s.submit("let saved = Left::make 1").unwrap();
    s.write("Right", "pub let read t = Data::read t");
    let right = s.submit("Right::read saved").unwrap();
    assert_eq!(right[..3], first[..3]);
    assert_ne!(right[3], first[4]);
    s.write("Leaf", "pub let k = 2");
    s.mismatch("Right::read saved");
    let next = s.submit(diamond).unwrap();
    assert!(first
        .iter()
        .zip(&next)
        .all(|(a, b)| a.generation != b.generation));
    s.write("Leaf", "pub let k = 1");
    assert_eq!(s.submit("Right::read saved").unwrap(), right);
}

#[test]
fn retained_groups_never_grant_constructor_access_or_owner_equality() {
    let mut s = Shell::new();
    s.write(
        "Data",
        "pub type opaque item { Item i32 } pub let make n = Item n
        pub let read x = match x { case Item n -> n } pub let equal x y = read x == read y",
    );
    let first = s.submit("let saved = Data::make 1").unwrap();
    assert_eq!(s.submit(READ).unwrap(), first);
    s.submit("Data::equal saved saved").unwrap();
    for text in [
        "saved == saved",
        "Data::Item 1",
        "match saved {case Data::Item n -> n}",
    ] {
        assert!(s.submit(text).is_err(), "{text}");
    }
    s.write("Data", "type item { Item i32 } pub let leak = Item 1");
    assert!(matches!(
        s.submit("Data::leak"),
        Err(ImportRejected::Module(Failure::Unsupported(_)))
    ));
    s.write("Data", DATA);
    s.mismatch(READ);
    assert!(s.submit("saved == saved").is_err());
}

#[test]
fn pre_start_rejections_release_capacity_and_interruption_keeps_refinements() {
    let mut s = Shell::new();
    s.submit("let keep ignored x = x").unwrap();
    s.submit("let id = keep ()").unwrap();
    let attempt = "let id = id (Data::Item 1)";
    assert!(matches!(
        s.run(attempt, 0, None),
        Err(ImportRejected::Module(Failure::Resource(Error::WorkLimit)))
    ));
    assert_eq!(
        s.run(attempt, 1 << 22, Some(Stop::Reject)),
        Err(ImportRejected::Submission(Rejected::Admission(())))
    );
    let mut cancelled = Vec::new();
    for _ in 0..=MODULE_LIMITS.max_entries {
        cancelled.push(s.run(attempt, 1 << 22, Some(Stop::Cancel)).unwrap());
    }
    let started = s.run(attempt, 1 << 22, Some(Stop::Interrupt)).unwrap();
    assert!(cancelled
        .iter()
        .all(|prior| prior[0].declaration != started[0].declaration));
    assert_eq!(s.submit("id (Data::Item 1)").unwrap(), started);
    assert!(s.submit("id true").is_err());
}

#[test]
fn entry_and_byte_limits_reject_new_generations_while_allowing_existing_ones() {
    for (count, padding) in [(MODULE_LIMITS.max_entries, 0), (4, 60_000)] {
        let mut s = Shell::new();
        let data = |i: usize| format!("{DATA}{}", " ".repeat(padding + i));
        s.write("Data", &data(0));
        let first = s.submit(SAVE).unwrap();
        for i in 1..count {
            s.write("Data", &data(i));
            s.submit("Data::Item 1").unwrap();
        }
        s.write("Data", &data(count));
        assert_eq!(
            s.submit("Data::Item 1"),
            Err(ImportRejected::Module(Failure::Resource(
                Error::SchemeLimit
            )))
        );
        s.write("Data", &data(0));
        assert_eq!(s.submit(READ).unwrap(), first);
    }
}

#[test]
fn identical_name_and_bytes_at_a_different_logical_path_are_distinct() {
    let mut session = Session::<()>::default();
    let mut run = |rev, path: &str| {
        let (mut sources, prelude) = library_sources().unwrap();
        let parsed = parse_phrase("Data::Item 1").unwrap();
        let phrase = resolve_phrase(&mut sources, &parsed, |n, _| {
            Ok::<_, ()>(Some(Module::new(n, path, DATA).unwrap()))
        })
        .unwrap();
        let mut work = 1 << 20;
        let ticket = session
            .prepare_with_imports(
                &sources,
                &phrase,
                prelude.config(rev),
                prelude.contracts(),
                &mut work,
                |c, _| Ok::<_, ()>(c.dependencies()[0].type_declarations()[0].id),
            )
            .unwrap();
        let (id, _) = ticket.begin_evaluation();
        id
    };
    let original = run(1, "a/Data.glia");
    assert_ne!(original, run(2, "b/Data.glia"));
    assert_eq!(original, run(3, "a/Data.glia"));
}

#[test]
fn unchanged_parent_cannot_consume_a_replaced_transitive_payload() {
    let mut s = Shell::new();
    s.write("Leaf", "pub type t { Value i32 }");
    s.write("Base", "pub type box { Box Leaf::t }");
    s.write(
        "Data",
        "pub type item { Item Base::box } pub let read t = match t { case Item n -> n }",
    );
    s.submit("let saved = Data::Item (Base::Box (Leaf::Value 1))")
        .unwrap();
    s.submit(READ).unwrap();
    s.write("Leaf", "pub type t { Value bool }");
    s.mismatch(READ);
    s.submit("let newer = Data::Item (Base::Box (Leaf::Value true))")
        .unwrap();
    s.mismatch("saved == newer");
    s.submit("saved == saved").unwrap();
    s.submit("newer == newer").unwrap();
}

#[test]
fn producer_positions_include_private_discard_alias_and_recursive_members() {
    let mut s = Shell::new();
    s.write("Data","let local = 1 let _ = local let rec first x = second x and second x = x + local pub let alias = first");
    let first = s.submit("Data::alias 1").unwrap();
    assert_eq!(
        first[0].definitions,
        ["local", "_", "first", "second", "alias"]
    );
    assert_eq!(s.submit("Data::alias 2").unwrap(), first);
}

#[test]
fn map_keys_track_module_replacement_and_restoration() {
    let mut s = Shell::new();
    let first = s.submit("let saved = {Data::Item 1: true}").unwrap();
    assert_eq!(first[0].name, "Data");
    let compare = "saved == {Data::Item 2: false}";
    assert_eq!(s.submit(compare).unwrap(), first);
    s.write("Data", &format!("{DATA} "));
    s.mismatch(compare);
    s.submit("saved == saved").unwrap();
    s.write("Data", DATA);
    assert_eq!(s.submit(compare).unwrap(), first);
}

#[test]
fn map_key_requirements_survive_import_aliases_and_publication() {
    let mut s = Shell::new();
    s.write(
        "Data",
        "pub type opaque item { Item i32 }
         pub let make n = Item n
         pub let internal n = {Item n: true}
         pub let store k v = {k: v}",
    );
    s.submit("let store = Data::store").unwrap();
    s.submit("let saved = Data::make 1").unwrap();
    s.submit("let id x = x").unwrap();
    s.submit("store 1 id").unwrap();
    s.submit("store true saved").unwrap();
    s.submit("Data::internal 1").unwrap();
    for text in [
        "store id true",
        "store saved 1",
        "{Data::internal 1: true}",
        "{saved: 1}",
        "{(1, saved): 1}",
    ] {
        assert!(
            matches!(
                s.submit(text),
                Err(ImportRejected::Submission(Rejected::Check(
                    Failure::Unsupported(_)
                )))
            ),
            "{text}"
        );
    }
    s.submit("store 1 saved").unwrap();
}

#[test]
fn empty_map_generalizes_both_variables_and_weak_maps_roll_back_both() {
    let mut s = Shell::new();
    s.submit("let empty = {}").unwrap();
    s.submit("let id x = x").unwrap();
    s.submit("if true then empty else {1: id}").unwrap();
    s.submit("if true then empty else {true: 1}").unwrap();
    s.submit("let weak = id {}").unwrap();
    let attempt = "let weak = if true then weak else {1: true}";
    assert_eq!(
        s.run(attempt, 1 << 22, Some(Stop::Reject)),
        Err(ImportRejected::Submission(Rejected::Admission(())))
    );
    s.run(attempt, 1 << 22, Some(Stop::Cancel)).unwrap();
    let next = r#"if true then weak else {"k": 1}"#;
    s.run(next, 1 << 22, Some(Stop::Interrupt)).unwrap();
    for text in [
        "if true then weak else {1: 1}",
        r#"if true then weak else {"k": true}"#,
    ] {
        assert!(matches!(
            s.submit(text),
            Err(ImportRejected::Submission(Rejected::Check(
                Failure::Mismatch { .. }
            )))
        ));
    }
    s.submit(next).unwrap();
}

#[test]
fn imported_nominal_key_requirements_reach_alternative_constructors() {
    let mut s = Shell::new();
    s.write(
        "Data",
        "pub type table<'k,'v> { Entries map<'k,'v> Single ('k,'v) }
         pub type opaque secret { Secret i32 }
         pub let secret = Secret 1",
    );
    s.submit("type wrapper<'a,'b> { Wrap Data::table<'a,'b> Other ('a,'b) }")
        .unwrap();
    s.submit("let id x = x").unwrap();
    for constructor in ["Data::Single", "Other"] {
        s.submit(&format!("{constructor} (1, id)")).unwrap();
        for key in ["id", "Data::secret"] {
            let text = format!("{constructor} ({key}, 1)");
            assert!(
                matches!(
                    s.submit(&text),
                    Err(ImportRejected::Submission(Rejected::Check(
                        Failure::Unsupported(_)
                    )))
                ),
                "{text}"
            );
        }
    }
    assert!(matches!(
        s.submit("type invalid { Bad Data::table<Data::secret, i32> }"),
        Err(ImportRejected::Submission(Rejected::Check(
            Failure::Unsupported(_)
        )))
    ));
    s.submit("type valid { Good Data::table<i32, Data::secret> }")
        .unwrap();
}

#[test]
fn retained_opaque_opt_in_keys_survive_replacement_and_restoration() {
    const OPT_IN: &str = "
        pub type opaque(eq) item { Item i32 }
        pub let make n = Item n
        pub let read x = match x { case Item n -> n }
    ";
    let mut s = Shell::new();
    s.write("Data", OPT_IN);
    let first = s.submit("let saved = Data::make 1").unwrap();
    let keyed = "let m = {saved: Data::make 1} in m == {saved: Data::make 2}";
    assert_eq!(s.submit(keyed).unwrap(), first);
    for text in ["Data::Item 1", "match saved {case Data::Item n -> n}"] {
        assert!(s.submit(text).is_err(), "{text}");
    }
    s.write("Data", &format!("{OPT_IN} "));
    s.mismatch("saved == Data::make 1");
    s.submit("saved == saved").unwrap();
    let next = s.submit("let other = Data::make 1").unwrap();
    assert_ne!(first, next);
    assert_eq!(
        s.submit("let m = {saved: Data::make 2} in m == {saved: Data::make 3}")
            .unwrap(),
        next
    );
    assert_eq!(
        s.submit("let m = {other: Data::make 2} in m == {other: Data::make 3}")
            .unwrap(),
        next
    );
    s.mismatch("let m = {saved: 1} in m == {other: 1}");
    s.write("Data", OPT_IN);
    assert_eq!(s.submit(keyed).unwrap(), first);
    s.submit("saved == saved").unwrap();
    assert_eq!(
        s.submit("let m = {Data::make 1: Data::make 2} in m == {Data::make 3: Data::make 4}")
            .unwrap(),
        first
    );
    s.submit("let m = {other: 1} in m == {other: 2}").unwrap();
    s.mismatch("let m = {saved: 1} in m == {other: 1}");
}
