use super::*;
use crate::{
    faults::TRIAL,
    ir,
    types::{JoinSource, Shape},
};

#[path = "../../tests/fixtures/pair_cases.rs"]
pub(super) mod cases;

fn checked(src: &str, planner: Planning) -> Analysis<'_> {
    analyze_with_prelude_and_planning(
        src,
        1,
        Prelude {
            source: cases::PRELUDE,
            revision: 9,
            contracts: &[],
        },
        &mut (1 << 21),
        planner,
    )
    .unwrap()
}

fn join_index(effect: JoinOperand) -> usize {
    let JoinSource::Join { index, .. } = effect.source() else {
        panic!()
    };
    index as usize
}

#[test]
fn pair_views_are_ordered_local_and_allocation_free() {
    for (name, src, expected) in cases::cases() {
        if expected != "checked" {
            continue;
        }
        let foreign = parse_file(&src).unwrap();
        for planner in [Planning::Full, Planning::Guarded] {
            let a = checked(&src, planner);
            TRIAL.set(Some((0, 0)));
            for expr in foreign.expressions() {
                assert!(a.pair(expr).is_none());
            }
            for expr in a.file().expressions() {
                let Expression::Pair(l, r) = expr.kind() else {
                    assert!(a.pair(expr).is_none());
                    continue;
                };
                let p = a.pair(expr).unwrap();
                let parent = a.fact(expr).unwrap();
                assert_eq!(p.expr.index(), expr.index());
                assert_eq!(p.span, expr.span());
                assert_eq!(p.judgment, parent.judgment);
                assert_eq!(p.effect, parent.effect);
                assert_eq!(p.effect.row(), p.judgment.evaluation);
                let slot = join_index(p.effect);
                let j = &a.graph().joins()[slot];
                assert_eq!(j.origin.span, p.span);
                assert_eq!(
                    (j.left, j.right, j.result),
                    (p.left.effect, p.right.effect, p.effect)
                );
                for (field, child) in [(p.left, l), (p.right, r)] {
                    let f = a.fact(child).unwrap();
                    assert_eq!(field.expr.index(), child.index());
                    assert_eq!(field.judgment, f.judgment);
                    assert_eq!(field.effect, f.effect);
                    assert_eq!(f.scope, parent.scope, "{name}");
                    if let JoinSource::Join { index, .. } = field.effect.source() {
                        assert!((index as usize) < slot);
                    }
                }
                if let (JoinSource::Join { index: x, .. }, JoinSource::Join { index: y, .. }) =
                    (j.left.source(), j.right.source())
                {
                    assert!(x < y);
                }
                if name == "same-row" {
                    assert_eq!(j.left.row(), j.right.row());
                    assert_ne!(j.left.source(), j.right.source());
                    assert_eq!(j.result.row(), j.left.row());
                }
            }
            assert_eq!(TRIAL.take().unwrap().0, 0);
            let result = ir::command::core_wat(
                &a,
                &mut (1 << 21),
                ir::command::SpecializationLimits::default(),
                ir::command::Limits {
                    functions: 0,
                    locals: 0,
                    operations: 0,
                    scratch_bytes: 0,
                    output_bytes: 0,
                },
            );
            let ir_rejected = [
                "ordered",
                "nested-order",
                "same-label",
                "different",
                "typed",
                "latent-mixed",
                "same-function",
                "latent-independent",
                "callback",
                "delay",
                "effects",
                "latent-rows",
                "latent-shared",
                "different-fields",
                "once-through-alias",
                "nested-once",
                "delayed-effect",
            ];
            let plan_rejected = [
                "closure",
                "same-row",
                "stored-id",
                "stored-alias",
                "stored-nested",
                "stored-literal",
                "stored-capture",
                "poly-twice",
                "two-weak",
                "poly-through-alias",
                "literal-sibling",
            ];
            if ir_rejected.contains(&name) {
                match result {
                    Err(ir::command::Failure::Ir(ir::Failure::Unsupported(origin))) => {
                        assert_eq!(origin.source, a.revision(), "{name}");
                        assert!(
                            src.get(origin.span.clone())
                                .is_some_and(|text| text.contains("perform")),
                            "{name}: {origin:?}"
                        );
                    }
                    other => {
                        panic!("{name}: expected IR primitive contract rejection, got {other:?}")
                    }
                }
            } else if plan_rejected.contains(&name) {
                match result {
                    Err(ir::command::Failure::Specialization(
                        ir::specialize::Failure::Unsupported(origin),
                    )) => {
                        assert_eq!(origin.source, a.revision(), "{name}");
                        assert!(origin.span.start < origin.span.end, "{name}");
                    }
                    other => panic!("{name}: expected specialization rejection, got {other:?}"),
                }
            } else if name == "deep4096" {
                assert_eq!(
                    result,
                    Err(ir::command::Failure::Specialization(
                        ir::specialize::Failure::WorkLimit
                    )),
                    "{name}"
                );
            } else {
                assert_eq!(
                    result,
                    Err(ir::command::Failure::Emission(
                        ir::command::EmitFailure::FunctionLimit
                    )),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn ir_rejects_missing_or_mismatched_pair_occurrences() {
    let src = "let id x = x let main () = let _ = (id 1, id 2) in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let mut a = checked(src, planner);
        let pair = a.file().expressions().find_map(|e| a.pair(e)).unwrap();
        let (left, parent) = (pair.left.expr.index(), pair.expr.index());
        let site = Origin {
            source: a.revision(),
            span: pair.span,
        };
        let other = checked(src, planner);
        let foreign = other
            .file()
            .expressions()
            .find_map(|e| other.pair(e))
            .unwrap();
        assert_eq!(join_index(pair.effect), join_index(foreign.effect));
        assert_eq!(pair.left.effect.row(), pair.right.effect.row());
        assert_ne!(pair.left.effect, pair.right.effect);
        for (index, replacement) in [
            (parent, Some(foreign.effect)),
            (parent, Some(pair.effect.row().into())),
            (left, Some(pair.right.effect)),
            (parent, None),
        ] {
            let saved = a.tables.facts[index];
            a.tables.facts[index] = replacement.map(|effect| Fact {
                effect,
                ..saved.unwrap()
            });
            assert_eq!(
                ir::Program::build(&a, &mut 4096).err(),
                Some(ir::Failure::InconsistentAnalysis(site.clone()))
            );
            a.tables.facts[index] = saved;
        }
        // A pair without references isolates the join's revision check.
        let mut a = checked("let main () = let _ = (1, ()) in ()", planner);
        let span = a.file().expressions().find_map(|e| a.pair(e)).unwrap().span;
        a.revision += 1;
        assert_eq!(
            ir::Program::build(&a, &mut 4096).err(),
            Some(ir::Failure::InconsistentAnalysis(Origin {
                source: a.revision,
                span
            }))
        );
    }
}

#[test]
fn fields_share_the_incoming_scope_only() {
    let src = "let main () = let x = 1 in let _ = ((let x = () in x), x) in ()";
    let a = checked(src, Planning::Guarded);
    let p = a.file().expressions().find_map(|e| a.pair(e)).unwrap();
    let shape = |f: PairField| a.graph().resolve(f.judgment.ty, &mut 256).unwrap().1;
    assert_eq!((shape(p.left), shape(p.right)), (Shape::Unit, Shape::I32));
    let outer = a.fact(p.right.expr).unwrap();
    let reference = a.graph().instance(outer.reference.unwrap()).unwrap();
    assert_eq!(Some(reference.binding), outer.scope);
    assert_eq!(outer.scope, a.fact(p.left.expr).unwrap().scope);
}

#[test]
fn product_instances_keep_weak_handles_and_alias_targets() {
    for planner in [Planning::Full, Planning::Guarded] {
        for (name, src, _) in cases::matrix() {
            if !matches!(
                name,
                "stored-capture" | "stored-alias" | "once-through-alias" | "nested-once"
            ) {
                continue;
            }
            let a = checked(&src, planner);
            let graph = a.graph();
            let binding = |s: &str| {
                a.bindings()
                    .iter()
                    .find(|b| &src[b.span.clone()] == s)
                    .unwrap()
                    .id
            };
            let declaration = binding(if name == "stored-alias" {
                "original"
            } else {
                "p"
            });
            let mut work = 1 << 20;
            let mut fields = Vec::new();
            for expr in a.file().expressions() {
                let Some(id) = a.fact(expr).unwrap().reference else {
                    continue;
                };
                let ins = graph.instance(id).unwrap();
                if ins.binding != binding("p") && &src[ins.origin.span.clone()] != "q" {
                    continue;
                }
                let view = graph.correspondence(id, &mut work).unwrap();
                assert_eq!(view.declaration(), declaration);
                assert_eq!(view.root().is_some(), name.starts_with("stored-"));
                let Shape::Pair(l, r) = graph.resolve(ins.ty, &mut work).unwrap().1 else {
                    panic!()
                };
                fields.push((l, r));
            }
            if name.starts_with("stored-") {
                assert_eq!(fields.len(), 2);
                assert_ne!(fields[0].0, fields[1].0);
                if name == "stored-capture" {
                    assert_eq!(fields[0].1, fields[1].1);
                    assert_eq!(fields[0].1, graph.initializer(binding("g")).unwrap().0.ty);
                }
            } else {
                assert!(fields.len() >= 2);
                assert!(fields.iter().all(|f| f == &fields[0]));
                let calls: Vec<_> = a
                    .tables
                    .stages
                    .iter()
                    .map(|s| &src[s.span.clone()])
                    .collect();
                let expected = ["mark 1", "mark 2", "mark 3"];
                assert_eq!(
                    calls,
                    &expected[..if name == "nested-once" { 3 } else { 2 }]
                );
            }
        }
    }
}

#[test]
fn performed_fields_keep_distinct_sites_and_typed_effects() {
    use crate::types::RowExpr;
    for (name, src, _) in cases::matrix() {
        if !matches!(name, "same-label" | "typed") {
            continue;
        }
        let a = checked(&src, Planning::Guarded);
        let pair = a.file().expressions().find_map(|e| a.pair(e)).unwrap();
        let label = |f: PairField| {
            let op = a.performed(f.expr).unwrap();
            assert_eq!(op.effect, f.effect);
            let RowExpr::Fixed(mut labels, origin) =
                a.graph().inspect(op.declared, &mut 100).unwrap()
            else {
                panic!()
            };
            assert_eq!(origin.span, f.expr.span());
            let l = labels.next().unwrap();
            assert!(labels.next().is_none());
            (l.name(), l.argument())
        };
        let observed = [label(pair.left), label(pair.right)];
        assert_ne!(pair.left.effect.source(), pair.right.effect.source());
        assert_eq!(
            observed,
            if name == "typed" {
                [("fail", Some("WriteError")), ("suspend", None)]
            } else {
                [("input", None); 2]
            }
        );
    }
}

#[test]
fn product_freeze_rejects_non_product_exports() {
    use crate::types::Initializer;
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work).unwrap();
    let start = tx.declaration().unwrap();
    let ty = tx.alloc(Shape::Variable).unwrap();
    let evaluation = tx.unknown().unwrap();
    assert_eq!(
        tx.freeze(
            start,
            Initializer::NonexpansiveProduct,
            Judgment { ty, evaluation },
            Origin {
                source: 1,
                span: 0..1
            }
        ),
        Err(Error::InvalidHandle)
    );
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    assert_eq!(graph.resolve(ty, &mut work), Err(Error::InvalidHandle));
}

#[test]
fn right_field_mismatch_rolls_back_the_left_refinement() {
    let source = cases::matrix()
        .into_iter()
        .find(|c| c.0 == "partial-rollback")
        .unwrap()
        .1;
    let file = parse_file(&source).unwrap();
    for planner in [Planning::Full, Planning::Guarded] {
        let mut graph = Graph::default();
        let mut expected = None;
        for _ in 0..2 {
            let budget = expected.unwrap_or(1 << 21);
            let mut work = budget;
            let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
            assert_eq!(tx.node_count(), 0);
            let mut span = 0..source.len();
            let Err(Problem::Solver(e @ Error::Mismatch { .. })) = check::command(
                &mut tx,
                &file,
                &source,
                1,
                &mut span,
                check::Declarations::default(),
                Retention::Conservative,
            ) else {
                panic!()
            };
            assert_eq!(&source[span], "(1, ())");
            assert_eq!(tx.commit(), Err(e));
            assert!(graph.joins().is_empty() && graph.constraints().is_empty());
            if let Some(cost) = expected {
                assert_eq!(budget - work, cost);
            }
            expected = Some(budget - work);
        }
    }
}
