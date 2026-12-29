use glia_frontend::{
    analysis::{
        analyze_sources_with_graph,
        session::{ImportRejected, Rejected, Session},
        Analysis, Failure, ModuleAnalysisConfig, Retention, SourceAnalysis, SourceSelection,
    },
    lookup::MODULE_LIMITS,
    parse_phrase,
    source::{resolve_modules, resolve_phrase, FhsLibrary, Module, SourceTable},
    types::{Error, Origin, Planning, RowExpr},
    Phrase,
};

fn library() -> FhsLibrary {
    FhsLibrary::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/imports"
    ))
    .unwrap()
}

fn command(slot: u32) -> SourceAnalysis<'static> {
    SourceAnalysis {
        command: slot,
        revision: 1,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        prelude: None,
        selection: SourceSelection::Empty,
    }
}

fn config(revision: u32) -> ModuleAnalysisConfig<'static> {
    ModuleAnalysisConfig {
        revision,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        prelude: None,
        selection: SourceSelection::Empty,
    }
}

fn names<'a>(deps: &'a [Analysis<'_>]) -> Vec<&'a str> {
    deps.iter()
        .map(|a| a.module_identity().unwrap().name())
        .collect()
}

#[test]
fn command_retains_one_producer_per_module_and_follows_aliases_one_edge_at_a_time() {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let slot = sources
        .push(include_str!("fixtures/imports/main.glia"))
        .unwrap();
    let library = library();
    let graph = resolve_modules(&mut sources, &[slot], |name, limit| {
        library.load_within(name, limit)
    })
    .unwrap();
    let check =
        || analyze_sources_with_graph(&sources, &graph, command(slot), &mut (1 << 20)).unwrap();
    let root = check();
    let mut work = 1000;
    assert_eq!(names(root.dependencies()), ["Base", "Left", "Right"]);
    for module in root.dependencies() {
        assert!(module.dependencies().is_empty());
        assert!(std::ptr::eq(module.sources().unwrap(), &sources));
    }
    let resolve = |consumer: &Analysis<'_>, module, member| {
        let import = consumer.imported(module, member).unwrap();
        let target = root
            .resolve_import(consumer, import.binding, &mut 100)
            .unwrap()
            .unwrap();
        assert_eq!(
            target
                .analysis
                .graph()
                .initializer(target.binding)
                .unwrap()
                .1,
            import.origin
        );
        assert!(consumer.graph().initializer(target.binding).is_err());
        assert!(target.analysis.graph().initializer(import.binding).is_err());
        target
    };
    let left = resolve(&root, "Left", "step").analysis;
    let right = resolve(&root, "Right", "step").analysis;
    let alias = left.definitions().next().unwrap().1.id;
    let imported = left.graph().initializer(alias).unwrap().2.unwrap();
    assert_eq!(imported, left.imported("Base", "add").unwrap().binding);
    assert!(root
        .resolve_import(left, alias, &mut work)
        .unwrap()
        .is_none());
    let a = resolve(left, "Base", "add");
    let b = resolve(right, "Base", "add");
    assert!(std::ptr::eq(a.analysis, b.analysis));
    assert_eq!(a.binding, b.binding);
    assert_eq!(a.analysis.definitions().count(), 3);
    let foreign = check();
    for consumer in [&foreign, &foreign.dependencies()[1]] {
        assert!(matches!(
            root.resolve_import(consumer, consumer.entry(), &mut work),
            Err(Failure::InvalidHandle)
        ));
    }
    assert!(matches!(
        root.resolve_import(left, right.entry(), &mut work),
        Err(Failure::InvalidHandle)
    ));
    assert!(matches!(
        left.resolve_import(left, imported, &mut work),
        Err(Failure::InvalidHandle)
    ));
    assert!(matches!(
        root.resolve_import(&root, root.entry(), &mut 0),
        Err(Failure::Resource(Error::WorkLimit))
    ));
}

#[test]
fn large_interface_keeps_unused_initializers_and_bounds_lookup_work() {
    let mut text = String::new();
    for n in 0..256 {
        text.push_str(&format!("pub let item{n} = {n}\n"));
    }
    text.push_str("let _ = 10\npub let alias = item255\n");
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let slot = sources
        .push("let main () = let _ = Wide::alias in ()")
        .unwrap();
    let graph = resolve_modules(&mut sources, &[slot], |name, _| {
        Ok::<_, ()>(Some(Module::new(name, "Wide.glia", text.clone()).unwrap()))
    })
    .unwrap();
    let root = analyze_sources_with_graph(&sources, &graph, command(slot), &mut (1 << 25)).unwrap();
    let id = root.imported("Wide", "alias").unwrap().binding;
    let mut work = 32;
    let hit = root.resolve_import(&root, id, &mut work).unwrap().unwrap();
    assert!(matches!(
        root.resolve_import(&root, id, &mut (31 - work)),
        Err(Failure::Resource(Error::WorkLimit))
    ));
    assert_eq!(
        root.resolve_import(&root, id, &mut (32 - work))
            .unwrap()
            .unwrap()
            .binding,
        hit.binding
    );
    assert_eq!(hit.analysis.definitions().count(), 258);
    assert_eq!(hit.analysis.definitions().last().unwrap().1.id, hit.binding);
    assert!(hit
        .analysis
        .graph()
        .initializer(hit.binding)
        .unwrap()
        .2
        .is_some());
}

#[test]
fn admission_borrows_the_closure_and_reanchors_only_the_copied_scheme() {
    let mut session = Session::<u32>::default();
    let library = library();
    let parsed = parse_phrase("let saved = Left::step").unwrap();
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let phrase = resolve_phrase(&mut sources, &parsed, |n, limit| {
        library.load_within(n, limit)
    })
    .unwrap();
    let mut work = 1 << 20;
    let prepared = session
        .prepare_with_imports(
            &sources,
            &phrase,
            config(91),
            &[],
            &mut work,
            |view, budget| {
                assert_eq!(names(view.dependencies()), ["Base", "Left"]);
                let Phrase::Definition(def) = view.parsed.root() else {
                    panic!()
                };
                let usage = view.fact(def.body).unwrap().reference.unwrap();
                let instance = view.graph.instance(usage).unwrap();
                let id = instance.binding;
                let (rhs, origin, _) = view.graph.initializer(id).unwrap();
                assert_eq!(
                    origin,
                    &Origin {
                        source: 91,
                        span: 12..22
                    }
                );
                let row = view.graph.inspect(rhs.evaluation, budget).unwrap();
                assert!(matches!(row, RowExpr::Fixed(_,site) if site==origin));
                assert!(view
                    .graph
                    .constraints()
                    .iter()
                    .all(|eq| eq.origin.source == 91));
                let target = view.resolve_import(id, budget).unwrap().unwrap();
                assert!(target.analysis.graph().instance(usage).is_err());
                let producer_origin = target
                    .analysis
                    .graph()
                    .initializer(target.binding)
                    .unwrap()
                    .1;
                assert_eq!(sources.resolve(producer_origin), Some("step"));
                let add = target.analysis.imported("Base", "add").unwrap();
                let base = view
                    .resolve_dependency(target.analysis, add.binding, budget)
                    .unwrap()
                    .unwrap();
                assert!(std::ptr::eq(base.analysis, &view.dependencies()[0]));
                assert!(view
                    .resolve_import(view.target.unwrap(), budget)
                    .unwrap()
                    .is_none());
                Ok::<_, ()>(view.target.unwrap())
            },
        )
        .unwrap();
    let (saved, eval) = prepared.begin_evaluation();
    eval.publish(17).unwrap();
    drop(sources);
    let next = parse_phrase("saved 40").unwrap();
    drop(
        session
            .prepare(&next, 92, &mut work, |v, w| {
                assert_eq!(*v.published(saved, w).unwrap().unwrap().value, 17);
                assert!(v.dependencies().is_empty());
                Ok::<_, ()>(())
            })
            .unwrap(),
    );
}

#[test]
fn group_imports_stay_out_of_publication_and_rejection_rolls_back() {
    let mut session = Session::<u32>::default();
    let library = library();
    let parsed = parse_phrase("let rec a x = Left::step x and b y = Right::step y").unwrap();
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let phrase = resolve_phrase(&mut sources, &parsed, |n, limit| {
        library.load_within(n, limit)
    })
    .unwrap();
    let mut work = 1 << 20;
    let mut stale = None;
    let result =
        session.prepare_with_imports(&sources, &phrase, config(1), &[], &mut work, |v, _| {
            stale = v.target;
            Err::<(), _>("cancelled")
        });
    assert!(matches!(
        result,
        Err(ImportRejected::Submission(Rejected::Admission("cancelled")))
    ));
    drop(result);
    let mut exact = (1 << 20) - work;
    let mut low = exact - 1;
    let exhausted = session
        .prepare_with_imports(&sources, &phrase, config(2), &[], &mut low, |_, _| {
            Ok::<_, ()>(())
        })
        .err();
    assert!(matches!(
        exhausted,
        Some(ImportRejected::Submission(Rejected::Check(
            Failure::Resource(Error::WorkLimit)
        )))
    ));
    let prepared = session
        .prepare_with_imports(&sources, &phrase, config(3), &[], &mut exact, |view, _| {
            assert_eq!(names(view.dependencies()), ["Base", "Left", "Right"]);
            assert!(view.graph.initializer(stale.unwrap()).is_err());
            assert_eq!(view.definition().unwrap().id, view.target.unwrap());
            assert_eq!(view.target_position(view.target_at(1).unwrap()), Some(1));
            assert_eq!(view.target_at(2), None);
            Ok::<_, ()>(())
        })
        .unwrap();
    drop(prepared);
    let missing = parse_phrase("a 2").unwrap();
    assert!(matches!(
        session.prepare(&missing, 4, &mut work, |_, _| Ok::<_, ()>(())),
        Err(Rejected::Check(Failure::Unresolved(_)))
    ));
    let prepared = session
        .prepare_with_imports(&sources, &phrase, config(5), &[], &mut work, |_, _| {
            Ok::<_, ()>(())
        })
        .unwrap();
    prepared
        .begin_evaluation()
        .1
        .publish_group(1, vec![2])
        .unwrap();
    let names = session.completion("", 0, Default::default(), None);
    assert_eq!(names.candidates.len(), 2);
}

#[test]
fn shared_resolution_does_not_schedule_another_commands_initializers() {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let first = sources
        .push("let main () = let _ = Left::step 1 in ()")
        .unwrap();
    let second = sources
        .push("let main () = let _ = Right::step 1 in ()")
        .unwrap();
    let library = library();
    let graph = resolve_modules(&mut sources, &[first, second], |n, limit| {
        library.load_within(n, limit)
    })
    .unwrap();
    for (slot, expected) in [(first, "Left"), (second, "Right")] {
        let root =
            analyze_sources_with_graph(&sources, &graph, command(slot), &mut (1 << 20)).unwrap();
        assert_eq!(names(root.dependencies()), ["Base", expected]);
    }
}

#[test]
fn submission_distinguishes_module_slots_from_revisions_and_rejects_foreign_tables() {
    let mut session = Session::<u32>::default();
    let parsed = parse_phrase("Net::expose 1").unwrap();
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let phrase = resolve_phrase(&mut sources, &parsed, |n, _| {
        Ok::<_, ()>(Some(
            Module::new(n, "Net.glia", "let expose x = missing").unwrap(),
        ))
    })
    .unwrap();
    let mut work = 1 << 20;
    let foreign = SourceTable::new(MODULE_LIMITS);
    assert!(matches!(
        session.prepare_with_imports(&foreign, &phrase, config(12), &[], &mut work, |_, _| Ok::<
            _,
            (),
        >(
            ()
        )),
        Err(ImportRejected::Module(Failure::InvalidHandle))
    ));
    let failure = session
        .prepare_with_imports(&sources, &phrase, config(13), &[], &mut work, |_, _| {
            Ok::<_, ()>(())
        })
        .err()
        .unwrap();
    let ImportRejected::Module(Failure::Unresolved(origin)) = failure else {
        panic!("{failure:?}")
    };
    assert_eq!(sources.resolve(&origin), Some("missing"));
    assert_eq!(sources.get(origin.source).unwrap().path, Some("Net.glia"));
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let missing = resolve_phrase(&mut sources, &parsed, |_, _| Ok::<_, ()>(None)).unwrap();
    let failure = session
        .prepare_with_imports(&sources, &missing, config(14), &[], &mut work, |_, _| {
            Ok::<_, ()>(())
        })
        .err()
        .unwrap();
    assert!(matches!(
        failure,
        ImportRejected::Submission(Rejected::Check(
            Failure::Unsupported(Origin { source: 14, .. })
                | Failure::Unresolved(Origin { source: 14, .. })
        ))
    ));
}

#[test]
fn shell_checks_ordinary_declarations_and_latent_operations_with_the_lookup_prelude() {
    let library = library();
    let (mut sources, prelude) = glia_frontend::lookup::library_sources().unwrap();
    let parsed = parse_phrase("let _ = Output::convert 65 in Output::emit \"hello\"").unwrap();
    let phrase = resolve_phrase(&mut sources, &parsed, |n, limit| {
        library.load_within(n, limit)
    })
    .unwrap();
    let mut session = Session::<u32>::default();
    let mut work = 1 << 20;
    drop(
        session
            .prepare_with_imports(
                &sources,
                &phrase,
                prelude.config(81),
                prelude.contracts(),
                &mut work,
                |view, budget| {
                    assert_eq!(names(view.dependencies()), ["Output"]);
                    assert!(view
                        .graph
                        .constraints()
                        .iter()
                        .all(|e| e.origin.source == 81));
                    for member in ["emit", "convert"] {
                        let producer = &view.dependencies()[0];
                        let (_, binding) = producer
                            .definitions()
                            .find(|(def, _)| def.binder.value.as_deref() == Some(member))
                            .unwrap();
                        assert!(view
                            .resolve_dependency(producer, binding.id, budget)
                            .unwrap()
                            .is_none());
                    }
                    Ok::<_, ()>(())
                },
            )
            .unwrap(),
    );
}

#[test]
fn copied_effect_evidence_points_to_the_referenced_member() {
    let source = "let test () !pure = let _ = Output::convert 65 in Output::emit \"hello\"";
    let library = library();
    let (mut sources, prelude) = glia_frontend::lookup::library_sources().unwrap();
    let parsed = parse_phrase(source).unwrap();
    let phrase = resolve_phrase(&mut sources, &parsed, |n, limit| {
        library.load_within(n, limit)
    })
    .unwrap();
    let mut session = Session::<u32>::default();
    let failure = session
        .prepare_with_imports(
            &sources,
            &phrase,
            prelude.config(82),
            prelude.contracts(),
            &mut (1 << 20),
            |_, _| Ok::<_, ()>(()),
        )
        .err()
        .unwrap();
    let ImportRejected::Submission(Rejected::Check(Failure::Conflict(conflict))) = failure else {
        panic!("{failure:?}")
    };
    assert_eq!(conflict.required.source, 82);
    assert_eq!(&source[conflict.required.span.clone()], "Output::emit");
    assert_eq!(conflict.pin().unwrap().origin.source, 82);
}

fn submit_import(
    session: &mut Session<()>,
    revision: u32,
    text: &str,
    library: &str,
) -> Option<ImportRejected<()>> {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    // Give Data slot 1, the same number as the first session revision.
    sources.push_auxiliary("").unwrap();
    let parsed = parse_phrase(text).unwrap();
    let phrase = resolve_phrase(&mut sources, &parsed, |name, _| {
        Ok::<_, ()>(Some(Module::new(name, "Data.glia", library).unwrap()))
    })
    .unwrap();
    let mut work = 1 << 20;
    let prepared = match session.prepare_with_imports(
        &sources,
        &phrase,
        config(revision),
        &[],
        &mut work,
        |_, _| Ok::<_, ()>(()),
    ) {
        Ok(prepared) => prepared,
        Err(error) => return Some(error),
    };
    let (_, evaluation) = prepared.begin_evaluation();
    match parsed.root() {
        Phrase::Definition(_) => {
            evaluation.publish(()).unwrap();
        }
        Phrase::Types(_) => assert!(evaluation.publish_types()),
        _ => (),
    }
    None
}

#[test]
fn session_revisions_and_dependency_slots_are_distinct_owners() {
    let mut session = Session::default();
    let data = "pub type item { Item i32 }";
    assert_eq!(
        submit_import(&mut session, 1, "type local { Local i32 }", data),
        None
    );
    assert!(matches!(
        submit_import(
            &mut session,
            2,
            "if true then Local 1 else Data::Item 1",
            data
        ),
        Some(ImportRejected::Submission(Rejected::Check(
            Failure::Mismatch { .. }
        )))
    ));
}

#[test]
fn published_imports_keep_their_equality_and_original_owner() {
    let mut session = Session::default();
    let data = "pub type item { Item i32 }";
    assert_eq!(
        submit_import(&mut session, 10, "let saved = Data::Item 1", data),
        None
    );
    assert_eq!(
        submit_import(&mut session, 11, "saved == saved", data),
        None
    );
    assert!(matches!(
        submit_import(
            &mut session,
            12,
            "saved == Data::Item 1",
            "pub type replacement { Item i32 }"
        ),
        Some(ImportRejected::Submission(Rejected::Check(
            Failure::Mismatch { .. }
        )))
    ));
}

#[test]
fn retained_equality_preserves_opacity_and_qualified_visibility() {
    let mut session = Session::default();
    let data = "pub type opaque secret { Secret i32 } pub type item { Item secret }
        pub let create n = Item (Secret n)";
    assert_eq!(
        submit_import(&mut session, 1, "let saved = Data::create 1", data),
        None
    );
    assert!(matches!(
        submit_import(&mut session, 2, "saved == saved", data),
        Some(ImportRejected::Submission(Rejected::Check(
            Failure::Unsupported(_)
        )))
    ));
    assert!(matches!(
        submit_import(&mut session, 3, "Item", data),
        Some(ImportRejected::Submission(Rejected::Check(
            Failure::Unresolved(_)
        )))
    ));
    assert_eq!(
        submit_import(&mut session, 4, "type holder { Hold Data::item }", data),
        None
    );
}
