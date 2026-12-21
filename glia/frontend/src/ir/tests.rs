use super::*;
use crate::analysis::{analyze_with_planning, Failure as CheckFailure};
use crate::types::{Join, JoinSource, Planning, RowExpr, Shape, Slot, Ty};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const UNIT: &str = include_str!("../../../../tests/glia/conformance/m1/unit-main.glia");
const IDENTITY: &str = include_str!("../../tests/fixtures/identity.glia");
const MERGED: &str = include_str!("../../tests/fixtures/merged-call.glia");

fn check(source: &str, inspect: impl Fn(&Program<'_>)) {
    for planner in PLANNERS {
        let mut work = 4096;
        let analysis = analyze_with_planning(source, 19, &mut work, planner).unwrap();
        let ir = Program::build(&analysis, &mut work).unwrap();
        assert_eq!(ir.source, source);
        assert_eq!(ir.revision, 19);
        assert_eq!(ir.entry, analysis.entry());
        assert_eq!(ir.roots().len(), analysis.file().definitions().len());
        assert_eq!(ir.nodes.len(), analysis.file().expression_count());
        for expr in analysis.file().expressions() {
            let node = &ir.nodes[expr.index()];
            let fact = analysis.fact(expr).unwrap();
            assert_eq!(node.span, expr.span());
            assert_eq!(node.scope, fact.scope);
            assert_eq!(node.judgment, fact.judgment);
            if let Op::Reference(instance) = node.op {
                assert_eq!(Some(instance.id), fact.reference);
            }
            if let Op::Let(local, _) = node.op {
                assert_eq!(Some(ir.local(local).binding), fact.binding);
            }
            if let Some(mut stages) = analysis.stages(expr) {
                assert_eq!(stages.len(), 1);
                let (arg, call) = stages.next().unwrap();
                let Op::Apply {
                    callee,
                    argument,
                    latent,
                    effect,
                } = node.op
                else {
                    panic!()
                };
                assert_eq!(ir.node(callee).judgment, call.callee);
                assert_eq!(ir.node(argument).judgment, call.argument);
                assert_eq!(argument.0, arg.index());
                assert_eq!(node.span, call.span);
                assert_eq!(node.judgment, call.result);
                assert_eq!(*latent, call.latent);
                assert!(std::ptr::eq(effect, &call.effect));
                assert_eq!(effect.row(), node.judgment.evaluation);
            }
        }
        inspect(&ir);
    }
}

impl Program<'_> {
    fn reference(&self, id: Id) -> &Instance {
        let Op::Reference(instance) = self.node(id).op else {
            panic!()
        };
        assert_eq!(instance.origin.span, self.node(id).span);
        assert_eq!(instance.ty, self.node(id).judgment.ty);
        instance
    }

    fn binding_at(&self, id: Id) -> (&Definition, Id) {
        let Op::Let(local, tail) = self.node(id).op else {
            panic!()
        };
        (self.local(local), tail)
    }

    // Identify the exact join directly, including its birth stamp.
    fn applied(&self, id: Id) -> &Join {
        let Op::Apply { effect, latent, .. } = self.node(id).op else {
            panic!()
        };
        let JoinSource::Join { index, .. } = effect.source() else {
            panic!()
        };
        let join = &self.graph.joins()[index as usize];
        assert_eq!(join.result, *effect);
        assert_eq!(join.right.row(), *latent);
        join
    }

    fn shape(&self, ty: Ty) -> Shape {
        self.graph.resolve(ty, &mut 32).unwrap().1
    }
}

#[test]
fn unit_entry_delays_its_body() {
    check(UNIT, |ir| {
        let [main] = ir.roots() else { panic!() };
        assert_eq!(main.binding, ir.entry);
        let Initializer::Function {
            parameter: None,
            ref span,
        } = main.kind
        else {
            panic!()
        };
        assert_eq!(&ir.source[span.clone()], "()");
        let body = ir.node(main.body);
        assert!(matches!(body.op, Op::Unit));
        let (entry, origin, _) = ir.graph.initializer(main.binding).unwrap();
        assert_eq!(origin.span, 4..8);
        let Shape::Arrow {
            argument,
            result,
            latent,
        } = ir.shape(entry.ty)
        else {
            panic!()
        };
        assert_eq!(ir.shape(argument), Shape::Unit);
        assert_eq!(ir.shape(result), Shape::Unit);
        assert_eq!(result, body.judgment.ty);
        assert_eq!(latent, body.judgment.evaluation);
        for row in [entry.evaluation, latent] {
            let RowExpr::Fixed(mut labels, _) = ir.graph.inspect(row, &mut 1).unwrap() else {
                panic!()
            };
            assert!(labels.next().is_none());
        }
    });
}

#[test]
fn identity_retains_two_instantiations_and_the_discarded_call() {
    check(IDENTITY, |ir| {
        let [id, main] = ir.roots() else { panic!() };
        let Initializer::Function {
            parameter: Some(x), ..
        } = id.kind
        else {
            panic!()
        };
        assert_eq!(ir.reference(id.body).binding, x);
        let variable = ir.node(id.body).judgment.ty;
        assert_eq!(ir.shape(variable), Shape::Variable);
        let (discard, tail) = ir.binding_at(main.body);
        assert!(discard.discard);
        assert_eq!(&ir.source[discard.span.clone()], "let _ = id 42");
        let mut uses = vec![];
        for (expr, span, expected) in [
            (discard.body, 38..43, Shape::I32),
            (tail, 49..54, Shape::Unit),
        ] {
            let call = ir.node(expr);
            assert_eq!(call.span, span);
            let Op::Apply {
                callee, argument, ..
            } = call.op
            else {
                panic!()
            };
            let instance = ir.reference(callee);
            assert_eq!(instance.binding, id.binding);
            let mut work = 128;
            let mut map = ir.graph.correspondence(instance.id, &mut work).unwrap();
            assert_eq!(map.declaration(), id.binding);
            let Some(Slot::Fresh(fresh)) = map.type_slot(variable).unwrap() else {
                panic!()
            };
            assert_eq!(ir.shape(fresh), expected);
            assert_eq!(call.judgment.ty, fresh);
            assert_eq!(ir.shape(ir.node(argument).judgment.ty), expected);
            uses.push((instance.id, fresh));
        }
        assert_ne!(uses[0].0, uses[1].0);
        assert_ne!(uses[0].1, uses[1].1);
    });
}

#[test]
fn shadowed_alias_and_computed_binding_keep_different_schemes() {
    check(
        "let id x = x let id = (id) let main () = let f = id id in let _ = f () in f ()",
        |ir| {
            let [original, alias, main] = ir.roots() else {
                panic!()
            };
            let Initializer::Alias(target) = alias.kind else {
                panic!()
            };
            assert_eq!(target, original.binding);
            assert_ne!(target, alias.binding);
            let Op::Group(name) = ir.node(alias.body).op else {
                panic!()
            };
            assert_eq!(ir.reference(name).binding, target);
            let (f, tail) = ir.binding_at(main.body);
            assert!(matches!(f.kind, Initializer::Value));
            let Op::Apply {
                callee, argument, ..
            } = ir.node(f.body).op
            else {
                panic!()
            };
            for operand in [callee, argument] {
                let use_site = ir.reference(operand);
                assert_eq!(use_site.binding, alias.binding);
                let mut work = 128;
                let map = ir.graph.correspondence(use_site.id, &mut work).unwrap();
                assert_eq!(map.declaration(), target);
                assert!(map.root().is_some());
            }
            let (discard, last) = ir.binding_at(tail);
            for expr in [discard.body, last] {
                let Op::Apply { callee, .. } = ir.node(expr).op else {
                    panic!()
                };
                let use_site = ir.reference(callee);
                assert_eq!(use_site.binding, f.binding);
                assert_eq!(use_site.ty, ir.node(f.body).judgment.ty);
                assert!(ir
                    .graph
                    .correspondence(use_site.id, &mut 128)
                    .unwrap()
                    .root()
                    .is_none());
            }
        },
    );
}

#[test]
fn local_function_captures_the_outer_parameter_before_shadowing() {
    check(
        "let outer x = let keep _ = x in let x = -2147483648 in keep x let main () = outer ()",
        |ir| {
            let [outer, _] = ir.roots() else { panic!() };
            let Initializer::Function {
                parameter: Some(x), ..
            } = outer.kind
            else {
                panic!()
            };
            let (keep, tail) = ir.binding_at(outer.body);
            let Initializer::Function {
                parameter: Some(discard),
                ref span,
            } = keep.kind
            else {
                panic!()
            };
            assert_eq!(&ir.source[span.clone()], "_");
            assert_ne!(discard, x);
            assert_eq!(ir.reference(keep.body).binding, x);
            let (inner, call) = ir.binding_at(tail);
            assert_ne!(x, inner.binding);
            assert!(matches!(ir.node(inner.body).op, Op::Integer(i32::MIN)));
            let Op::Apply {
                callee, argument, ..
            } = ir.node(call).op
            else {
                panic!()
            };
            assert_eq!(ir.reference(callee).binding, keep.binding);
            assert_eq!(ir.reference(argument).binding, inner.binding);
        },
    );
}

#[test]
fn merged_arrow_keeps_the_invoked_occurrence_and_its_own_latent_row() {
    check(MERGED, |ir| {
        let [_, _, main] = ir.roots() else { panic!() };
        let (g, tail) = ir.binding_at(main.body);
        let (discard, last) = ir.binding_at(tail);
        let Op::Apply { argument, .. } = ir.node(discard.body).op else {
            panic!()
        };
        let passed = ir.reference(argument);
        let call = ir.node(last);
        let Op::Apply {
            callee,
            latent: &latent,
            ..
        } = call.op
        else {
            panic!()
        };
        let invoked = ir.reference(callee);
        assert_ne!(passed.id, invoked.id);
        assert_eq!(passed.binding, g.binding);
        assert_eq!(invoked.binding, g.binding);
        let Shape::Arrow { latent: winner, .. } = ir.shape(invoked.ty) else {
            panic!()
        };
        assert_ne!(latent, winner);
        let [eq] = ir.graph.constraints() else {
            panic!()
        };
        assert_eq!((winner, latent), (eq.left, eq.right));
        assert_eq!(call.judgment.evaluation, latent);
        assert_eq!(
            ir.applied(last).right.source(),
            JoinSource::Call(invoked.id)
        );
    });
}

#[test]
fn refined_variable_keeps_the_unknown_row_without_inventing_a_call_link() {
    check(
        "let apply f = f () let use g = let _ = apply g in g () let main () = ()",
        |ir| {
            let [_, use_g, _] = ir.roots() else { panic!() };
            let (_, tail) = ir.binding_at(use_g.body);
            let call = ir.node(tail);
            let Op::Apply {
                callee,
                latent: &latent,
                ..
            } = call.op
            else {
                panic!()
            };
            let instance = ir.reference(callee);
            let (root, shape) = ir.graph.resolve(instance.ty, &mut 32).unwrap();
            assert_ne!(root, instance.ty);
            assert!(matches!(shape, Shape::Arrow { latent: row, .. } if row == latent));
            assert!(matches!(
                ir.graph.inspect(latent, &mut 1),
                Ok(RowExpr::Unknown)
            ));
            assert_eq!(ir.applied(tail).right.source(), JoinSource::Row);
        },
    );
}

#[test]
fn equal_rows_keep_distinct_call_occurrences() {
    check("let f () = () let main () = let _ = f () in f ()", |ir| {
        let [_, main] = ir.roots() else { panic!() };
        let (discard, tail) = ir.binding_at(main.body);
        let first = ir.applied(discard.body);
        let last = ir.applied(tail);
        assert_eq!(first.result.row(), last.result.row());
        assert_ne!(first.result.source(), last.result.source());
        for id in [discard.body, tail] {
            let Op::Apply { callee, .. } = ir.node(id).op else {
                panic!()
            };
            assert_eq!(
                ir.applied(id).right.source(),
                JoinSource::Call(ir.reference(callee).id)
            );
        }
    });
}

#[test]
fn computed_callee_does_not_inherit_the_inner_reference() {
    check("let id x = x let main () = (id id) ()", |ir| {
        let [_, main] = ir.roots() else { panic!() };
        let Op::Apply { callee, .. } = ir.node(main.body).op else {
            panic!()
        };
        let Op::Group(inner) = ir.node(callee).op else {
            panic!()
        };
        assert!(matches!(
            ir.applied(inner).right.source(),
            JoinSource::Call(_)
        ));
        assert_eq!(ir.applied(main.body).right.source(), JoinSource::Row);
    });
}

#[test]
fn checked_forms_beyond_unary_ir_are_unsupported_even_when_unused() {
    for (source, unsupported) in [
        ("let f x y = x let main () = ()", "let f x y = x"),
        ("let main () = let _ = 1 + 1 in ()", "1 + 1"),
        ("let neg x = -x let main () = ()", "-x"),
        (
            "let id = func x -> x let main () = ()",
            "let id = func x -> x",
        ),
        (
            "let id = ((func x -> x)) let main () = ()",
            "let id = ((func x -> x))",
        ),
        ("let main () = (func x -> x) ()", "func x -> x"),
        ("let id x = x let _ = id id () let main () = ()", "id id ()"),
    ] {
        for planner in PLANNERS {
            let analysis = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let Some(Failure::Unsupported(site)) = Program::build(&analysis, &mut 4096).err()
            else {
                panic!("expected unsupported lowering for {source}")
            };
            assert_eq!(site.source, 19);
            assert_eq!(&source[site.span], unsupported);
        }
    }
}

#[test]
fn every_work_cutoff_and_failed_reservation_leave_the_analysis_reusable() {
    for source in [UNIT, IDENTITY, MERGED] {
        for planner in PLANNERS {
            let analysis = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
            let cost = (analysis.bindings().len() + analysis.file().expression_count()) as u32;
            for mut work in 0..cost {
                assert_eq!(
                    Program::build(&analysis, &mut work).err(),
                    Some(Failure::WorkLimit)
                );
                assert_eq!(work, 0);
            }
            for fail in [1, 2, 0] {
                let mut work = cost;
                faults::TRIAL.set(Some((0, fail)));
                let result = Program::build(&analysis, &mut work);
                let (requests, _) = faults::TRIAL.take().unwrap();
                assert_eq!(work, 0);
                if fail == 0 {
                    assert_eq!(requests, 2);
                    assert_eq!(result.unwrap().entry, analysis.entry());
                } else {
                    assert_eq!(requests, fail);
                    assert_eq!(result.err(), Some(Failure::Allocation));
                }
            }
            println!("{} bytes, {cost} work units", source.len());
        }
    }
}

#[test]
fn invalid_unused_initializers_stop_before_ir() {
    for planner in PLANNERS {
        assert!(matches!(
            analyze_with_planning("let unused = 42 () let main () = ()", 7, &mut 4096, planner),
            Err(CheckFailure::NotCallable(_))
        ));
        assert!(matches!(
            analyze_with_planning("let main () = let _ = 1 + () in ()", 7, &mut 4096, planner),
            Err(CheckFailure::Mismatch { .. })
        ));
    }
}

#[test]
fn deep_and_wide_programs_build_and_drop_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let deep = format!("let main () = {}()", "let _ = () in ".repeat(6000));
            let wide = format!("let main () = () {}", "let _ = 42 ".repeat(6000));
            for (src, roots) in [(deep, 1), (wide, 6001)] {
                for planner in PLANNERS {
                    let mut work = 1_000_000;
                    let analysis = analyze_with_planning(&src, 1, &mut work, planner).unwrap();
                    let ir = Program::build(&analysis, &mut work).unwrap();
                    assert_eq!(ir.roots().len(), roots);
                    assert_eq!(ir.definitions.len(), 6001);
                    assert_eq!(ir.roots()[0].binding, ir.entry);
                    assert!(ir.definitions[1..].iter().all(|d| d.discard));
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
