//! Mutation checks against the committed analysis contract used by the shared
//! IR builder and planner. Every mutation must stop as an explicit analysis or
//! planning error rather than reaching emission or panicking.
use super::*;
use crate::ir::{Failure as IrFailure, Program};
use crate::types::{Initializer, Planning};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

fn graph_only_reference(
    a: &mut Analysis<'_>,
    planner: Planning,
) -> (usize, crate::types::Instance) {
    let expr = a
        .file
        .expressions()
        .find(|expr| matches!(expr.kind(), Expression::Name(_)))
        .unwrap();
    let index = expr.index();
    let judgment = a.fact(expr).unwrap().judgment;
    let site = Origin {
        source: a.revision,
        span: expr.span(),
    };
    let mut work = 4096;
    let mut tx = a.graph.begin_with_planning(&mut work, planner).unwrap();
    let mark = tx.declaration().unwrap();
    let id = tx
        .freeze(
            mark,
            Initializer::Other,
            judgment,
            Origin {
                source: 89,
                span: 4..9,
            },
        )
        .unwrap();
    let instance = tx.instantiate(id, site).unwrap();
    tx.commit().unwrap();
    assert!(a.binding(id).is_none());
    assert_eq!(a.graph.initializer(id).unwrap().1.source, 89);
    (index, instance)
}

#[test]
fn wrong_binder_origin_is_inconsistent() {
    for planner in PLANNERS {
        let source = "let first = () let main () = first";
        let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
        let id = a.bindings()[0].id;
        assert!(a.graph().initializer(id).is_ok());
        a.tables.bindings[0].span = 0..1;
        let start = source.rfind("first").unwrap();
        assert_eq!(
            Program::build(&a, &mut 4096).err(),
            Some(IrFailure::InconsistentAnalysis(Origin {
                source: 19,
                span: start..source.len(),
            }))
        );
    }
}

#[test]
fn dormant_graph_only_identities_are_inconsistent() {
    for planner in PLANNERS {
        for source in [
            "let first = () let main () = first",
            "let first () = () let main () = first ()",
            "let first = () let _ = first let main () = ()",
            "let first = () let unused () = (first) let main () = ()",
        ] {
            let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let (index, instance) = graph_only_reference(&mut a, planner);
            a.tables.facts[index].as_mut().unwrap().reference = Some(instance.id);
            assert_eq!(
                Program::build(&a, &mut 4096).err(),
                Some(IrFailure::InconsistentAnalysis(instance.origin.clone()))
            );
        }
    }
}

#[test]
fn stale_alias_edges_are_inconsistent() {
    for planner in PLANNERS {
        for source in [
            "let first () = () let unused = (first) let main () = ()",
            "let first = () let a = first let b = a let main () = b",
            "let first = () let main () = let unused = first in ()",
        ] {
            let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let other = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let target = a.bindings()[0].id;
            let stale = other.bindings()[0].id;
            assert_eq!(stale.index, target.index);
            assert_ne!(stale, target);
            let alias = a
                .tables
                .bindings
                .iter()
                .position(|binding| binding.kind == BindingKind::Alias(target))
                .unwrap();
            a.tables.bindings[alias].kind = BindingKind::Alias(stale);
            let failure = Program::build(&a, &mut 4096).err().unwrap();
            let IrFailure::InconsistentAnalysis(origin) = failure else {
                panic!("expected inconsistent analysis, got {failure:?}");
            };
            assert_eq!(origin.source, 19);
            assert!(source.get(origin.span.clone()).is_some());
        }
    }
}

#[test]
fn graph_only_alias_targets_are_inconsistent() {
    for planner in PLANNERS {
        let source = "let first () = () let unused = (first) let main () = ()";
        let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
        let target = a.bindings()[0].id;
        let (_, instance) = graph_only_reference(&mut a, planner);
        assert_ne!(instance.binding, target);
        let alias = a
            .tables
            .bindings
            .iter()
            .position(|binding| binding.kind == BindingKind::Alias(target))
            .unwrap();
        a.tables.bindings[alias].kind = BindingKind::Alias(instance.binding);
        let failure = Program::build(&a, &mut 4096).err().unwrap();
        let IrFailure::InconsistentAnalysis(origin) = failure else {
            panic!("expected inconsistent analysis, got {failure:?}");
        };
        assert_eq!(origin.source, 19);
        assert!(source.get(origin.span.clone()).is_some());
    }
}

#[test]
fn missing_source_fact_is_not_an_ordinary_declaration() {
    for planner in PLANNERS {
        for (source, rhs) in [
            ("let first = () let main () = first", "first"),
            (
                "let first = () let unused = (first) let main () = ()",
                "first",
            ),
        ] {
            let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let foreign = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let id = a.bindings()[0].id;
            assert!(Program::build(&a, &mut 4096).is_ok());
            a.tables.bindings[0].id = foreign.bindings()[0].id;
            assert!(a.graph().initializer(id).is_ok());
            assert!(a.binding(id).is_none());
            let start = source.rfind(rhs).unwrap();
            assert_eq!(
                Program::build(&a, &mut 4096).err(),
                Some(IrFailure::InconsistentAnalysis(Origin {
                    source: a.revision(),
                    span: start..start + rhs.len(),
                }))
            );
        }
    }
}

#[test]
fn registered_ordinary_alias_requires_the_exact_edge() {
    let source = "let unused = (Byte::of_i32) let main () = ()";
    for planner in PLANNERS {
        let (items, n) = ordinary_tests::checks::inventory("All");
        let mut a = analyze_with_ordinary(
            source,
            19,
            None,
            &items[..n],
            &mut 4096,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let other = analyze_with_ordinary(
            source,
            19,
            None,
            &items[..n],
            &mut 4096,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let BindingKind::Alias(id) = a.bindings()[0].kind else {
            panic!()
        };
        let BindingKind::Alias(stale) = other.bindings()[0].kind else {
            panic!()
        };
        assert_eq!(id.index, stale.index);
        assert_ne!(id, stale);
        a.tables.bindings[0].kind = BindingKind::Alias(stale);
        assert!(matches!(
            Program::build(&a, &mut 4096),
            Err(IrFailure::InconsistentAnalysis(_))
        ));
        a.tables.bindings[0].kind = BindingKind::Alias(id);
        let start = source.find("(Byte::of_i32)").unwrap();
        assert_eq!(
            Program::build(&a, &mut 4096).err(),
            Some(IrFailure::Unsupported(Origin {
                source: 19,
                span: start..start + "(Byte::of_i32)".len(),
            }))
        );
    }
}

#[test]
fn stale_operation_identity_and_exchanged_stage_effects_are_inconsistent() {
    let prelude =
        "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\n\
operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}";
    let revision = 5;
    let a_span = prelude.find("IO::read_byte").unwrap();
    let b_span = prelude.find("IO::write_string").unwrap();
    let contracts = [
        OperationDeclaration {
            kind: OperationKind::ReadByte,
            origin: Origin {
                source: revision,
                span: a_span..a_span + "IO::read_byte".len(),
            },
        },
        OperationDeclaration {
            kind: OperationKind::WriteString,
            origin: Origin {
                source: revision,
                span: b_span..b_span + "IO::write_string".len(),
            },
        },
    ];
    let source = "let main () = let _ = perform IO::read_byte () in \
        perform IO::write_string \"x\"";
    for planner in PLANNERS {
        let analyze = |work: &mut u32| {
            analyze_with_prelude_and_planning(
                source,
                1,
                Prelude {
                    source: prelude,
                    revision,
                    contracts: &contracts,
                },
                work,
                planner,
            )
            .unwrap()
        };
        let mut a = analyze(&mut 4096);
        let other = analyze(&mut 4096);
        assert!(Program::build(&a, &mut 4096).is_ok());
        let stale = other.tables.operations.as_ref().unwrap().uses[0].declaration;
        assert!(a.operation(stale).is_none());
        let valid = a.tables.operations.as_ref().unwrap().uses[0].declaration;
        let wrong = a.tables.operations.as_ref().unwrap().uses[1].declaration;
        for id in [stale, wrong] {
            a.tables.operations.as_mut().unwrap().uses[0].declaration = id;
            assert!(matches!(
                Program::build(&a, &mut 4096),
                Err(IrFailure::InconsistentAnalysis(_))
            ));
        }
        a.tables.operations.as_mut().unwrap().uses[0].declaration = valid;
        assert!(Program::build(&a, &mut 4096).is_ok());

        let source = "let id x = x let main () = let _ = id 1 in let _ = id 2 in ()";
        let mut b = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
        assert!(Program::build(&b, &mut 4096).is_ok());
        let first = b.tables.stages[0].effect;
        let second = b.tables.stages[1].effect;
        assert_ne!(first, second);
        assert_eq!(first.row(), second.row());
        b.tables.stages[0].effect = second;
        assert!(matches!(
            Program::build(&b, &mut 4096),
            Err(IrFailure::InconsistentAnalysis(_))
        ));
    }
}

#[test]
fn linked_declaration_charges_the_selected_closure_and_hides_owner_only_layouts() {
    use crate::source::{resolve_modules, Module, SourceLimits};
    use crate::types::DeclarationId;

    let mut sources = SourceTable::new(SourceLimits::new(16, 4096, 32768));
    let command = sources
        .push("let main () = let _ = Left::x in let _ = Right::x in ()")
        .unwrap();
    let sibling = sources
        .push("let main () = let _ = Other::x in ()")
        .unwrap();
    let graph = resolve_modules(&mut sources, &[command, sibling], |name, _| {
        let source = match name {
            "Core" => {
                "
                type secret { Secret }
                pub type opaque key { Key }
                pub type wrap { Wrap key }
                pub type opaque(eq) token { Token secret }
                pub let x = Wrap Key
            "
            }
            "Left" | "Right" => "pub let x = Core::x",
            "Other" => "pub type t { T } pub let x = T",
            _ => panic!("{name}"),
        };
        Ok::<_, ()>(Some(
            Module::new(name, format!("lib/{name}.glia"), source).unwrap(),
        ))
    })
    .unwrap();
    let analysis = analyze_sources_with_graph(
        &sources,
        &graph,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &mut 1_000_000,
    )
    .unwrap();
    let links = analysis.meta.as_ref().unwrap().linked.as_deref().unwrap();
    assert_eq!(links.len(), 2);
    let core = graph.module("Core").unwrap().slot();
    let wrap = DeclarationId::in_module(sources.generation_of(core), 2);
    let lookup = |id, work: &mut u32| linked_declaration(links, id, work);
    let visible = lookup(wrap, &mut 100).unwrap().unwrap();
    assert_eq!(visible.name, "wrap");
    assert!(visible.equality.comparable);
    assert!(!visible.public_equality.comparable);
    for link in links {
        let via = linked_declaration(std::slice::from_ref(link), wrap, &mut 100)
            .unwrap()
            .unwrap();
        assert!(std::ptr::eq(via, visible));
    }
    let other = DeclarationId::in_module(
        sources.generation_of(graph.module("Other").unwrap().slot()),
        0,
    );
    let token = DeclarationId::in_module(sources.generation_of(core), 3);
    assert!(
        linked_type(links, token, &mut 100)
            .unwrap()
            .unwrap()
            .public_equality
            .comparable
    );
    for id in [
        wrap,
        token,
        DeclarationId::in_module(sources.generation_of(core), 0),
        DeclarationId::in_module(sources.generation_of(core), 1),
        other,
    ] {
        let mut work = 100;
        let result = lookup(id, &mut work).unwrap();
        assert_eq!(result.is_some(), id == wrap);
        let cost = 100 - work;
        assert!(cost > 0);
        assert!(matches!(lookup(id, &mut (cost - 1)), Err(Error::WorkLimit)));
        let mut exact = cost;
        assert_eq!(lookup(id, &mut exact).unwrap(), result);
        assert_eq!(exact, 0);
    }
}

#[test]
fn foreign_binders_with_matching_indices_do_not_become_local_symbols() {
    for planning in PLANNERS {
        for source in [
            "let f n = n + 1 let main () = let _ = f 1 in ()",
            "let main () = let _ = (func n -> n + 1) 1 in ()",
            "let main () = let (x, y) = (1, 2) in let _ = x + y in ()",
        ] {
            let check = || analyze_with_planning(source, 19, &mut 4096, planning).unwrap();
            let mut a = check();
            let foreign = check();
            Program::build(&a, &mut 4096).unwrap();
            let site = if let Some(parameter) =
                a.tables.parameters.iter_mut().find(|f| f.binding.is_some())
            {
                &mut parameter.binding
            } else {
                &mut a
                    .tables
                    .patterns
                    .iter_mut()
                    .flatten()
                    .find(|f| f.binding.is_some())
                    .unwrap()
                    .binding
            };
            let id = site.unwrap();
            let other = foreign
                .bindings()
                .iter()
                .find(|b| b.id.index == id.index)
                .unwrap();
            assert_ne!(other.id, id);
            *site = Some(other.id);
            assert!(
                matches!(Program::build(&a,&mut 4096),Err(IrFailure::InconsistentAnalysis(origin)) if origin.span==other.span)
            );
        }
    }
}

#[test]
fn exchanged_import_references_do_not_retarget_a_call() {
    use crate::source::{resolve_modules, Module, SourceTable};
    let mut sources = SourceTable::new(crate::lookup::MODULE_LIMITS);
    let command = sources
        .push("let _ = Left::run 1 let _ = Right::run 2 let main () = ()")
        .unwrap();
    let graph = resolve_modules(&mut sources, &[command], |name, _| {
        Ok::<_, ()>(Some(
            Module::new(name, format!("{name}.glia"), "pub let run x = x + 1").unwrap(),
        ))
    })
    .unwrap();
    for planning in PLANNERS {
        let mut a = analyze_sources_with_graph(
            &sources,
            &graph,
            SourceAnalysis {
                command,
                revision: 99,
                prelude: None,
                planning,
                retention: Retention::Conservative,
                selection: SourceSelection::Empty,
            },
            &mut 16384,
        )
        .unwrap();
        Program::build(&a, &mut 16384).unwrap();
        let mut refs = a
            .file
            .expressions()
            .filter(|e| matches!(e.kind(), Expression::Name(_)));
        let first = refs.next().unwrap();
        let second = refs.next().unwrap();
        a.tables.facts[first.index()].as_mut().unwrap().reference =
            a.fact(second).unwrap().reference;
        assert!(
            matches!(Program::build(&a,&mut 16384),Err(IrFailure::InconsistentAnalysis(origin)) if origin.source==command && origin.span==first.span())
        );
    }
}
