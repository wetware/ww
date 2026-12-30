//! Expected source evidence, shared by native tests and ordinary P3 Cells.
use glia_frontend::{
    analysis::{Analysis, Failure},
    types::{Conflict, Graph, JoinSource, Mapping, Row, RowExpr, Shape},
    Expression,
};

pub fn rejection(case: &str, src: &str, failure: Failure) -> &'static str {
    let Failure::Conflict(c) = failure else {
        panic!("expected effect conflict")
    };
    check_conflict(case, src, &c)
}

fn check_conflict(case: &str, src: &str, c: &Conflict) -> &'static str {
    assert_eq!(c.required.source, 1);
    assert_eq!(c.primary.source, 1);
    let primary = &src[c.primary.span.clone()];
    let (label, arg, op) = match case {
        "typed" => ("fail", Some("WriteError"), "perform Trace::fail ()"),
        "pause" => ("suspend", None, "perform Trace::pause ()"),
        "nested" | "caller" => ("input", None, "perform Trace::read ()"),
        "right" => ("output", None, "perform Trace::emit 8"),
        "force" => ("output", None, "perform Trace::emit x"),
        _ => ("output", None, "perform Trace::emit 7"),
    };
    assert_eq!(c.label.name(), label);
    assert_eq!(c.label.argument(), arg);
    assert_eq!(&src[c.required.span.clone()], op);
    assert!(!c.absence.is_empty());
    if matches!(case, "no-pin" | "reverse" | "prior-empty") {
        assert!(c.pin().is_none());
        return "inferred";
    }
    let pin = c.pin().unwrap();
    assert_eq!(pin.origin.source, 1);
    assert!(!pin.multiple);
    let at = if case == "prior-pin" {
        src.find("!pure")
    } else {
        src.rfind("!pure")
    }
    .unwrap();
    assert_eq!(pin.origin.span, at..at + 5);
    let usage = match case {
        "first" | "mono" => Some(src.find("a ()").unwrap()),
        "second" => Some(src.rfind("a ()").unwrap()),
        "competing" | "swapped" => Some(src.rfind("other").unwrap()),
        "prior-pin" | "leaf-match" => Some(src.find("k a in").unwrap() + 2),
        "direct" | "wrapper" => Some(src.rfind("checked").unwrap()),
        "capture" => Some(src.rfind("outer").unwrap()),
        _ => None,
    };
    if let Some(start) = usage {
        let replay = pin.replay.as_ref().unwrap();
        assert_eq!(replay.usage.span.start, start);
        assert_eq!(replay.original, pin.origin);
        assert_eq!(
            primary,
            if matches!(case, "first" | "mono" | "wrapper") {
                "wrap"
            } else {
                "writer"
            }
        );
        if matches!(case, "first" | "second" | "mono") {
            assert_ne!(replay.binding, replay.declaration);
            assert_eq!(&src[replay.binding_origin.span.clone()], "a");
            assert_eq!(&src[replay.declaration_origin.span.clone()], "p");
        }
    } else {
        assert!(pin.replay.is_none());
        assert_eq!(c.primary, pin.origin);
    }
    label
}

// Only used on small closed fixture expressions with no flexible operands.
fn effects(g: &Graph, row: Row, work: &mut u32, expected: &[&str]) {
    let mut stack = vec![row];
    let mut labels = Vec::new();
    while let Some(row) = stack.pop() {
        match g.inspect(row, work).unwrap() {
            RowExpr::Fixed(set, _) => labels.extend(set.map(|l| l.name())),
            RowExpr::Union(left, right, _) => stack.extend([right, left]),
            RowExpr::Unknown | RowExpr::Difference(..) => panic!("expected a closed expression"),
        }
    }
    assert_eq!(labels, expected);
}

pub fn success(case: &str, a: &Analysis<'_>, work: &mut u32) {
    let g = a.graph();
    let main = a.file().definitions().next_back().unwrap().body;
    if case == "plain" {
        assert!(g.constraints().is_empty());
        return;
    }
    // With annotations even a definition preceding the pin can affect
    // the selected derivation. No construction may lose its binary path.
    assert!(g.joins().iter().all(|j| j.identity.is_none()));
    for expr in a.file().definitions().map(|d| d.body) {
        if let Some(op) = a.performed(expr) {
            let j = g.joins().iter().find(|j| j.result == op.effect).unwrap();
            assert_eq!(j.origin.span, expr.span());
            assert_eq!(j.right.row(), op.declared);
            assert_eq!(j.left.row(), op.argument.evaluation);
        }
    }
    if case == "capture-ok" {
        // The captured callback control annotates a local definition.
        assert_eq!(case, "capture-ok");
        let (outer, _) = a
            .definitions()
            .find(|(d, _)| d.binder.value.as_deref() == Some("outer"))
            .unwrap();
        let Expression::Let(inner, _) = outer.body.kind() else {
            panic!()
        };
        assert!(g
            .constraints()
            .iter()
            .any(|eq| eq.origin.span == *inner.pure.as_ref().unwrap()
                && eq.left == a.fact(inner.body).unwrap().judgment.evaluation));
        return;
    }
    let (def, b) = a.definitions().find(|(d, _)| d.pure.is_some()).unwrap();
    let mut ty = g.initializer(b.id).unwrap().0.ty;
    for i in 0..def.parameters.len() {
        let Shape::Arrow { latent, result, .. } = g.resolve(ty, work).unwrap().1 else {
            panic!()
        };
        if i + 1 == def.parameters.len() {
            assert_eq!(latent, a.fact(def.body).unwrap().judgment.evaluation);
            if let Some(span) = def.pure.as_ref() {
                let eq = g
                    .constraints()
                    .iter()
                    .find(|eq| eq.origin.span == *span)
                    .unwrap();
                assert_eq!(eq.left, latent);
                assert!(matches!(g.inspect(latent, work), Ok(RowExpr::Union(..))));
                let RowExpr::Fixed(mut empty, _) = g.inspect(eq.right, work).unwrap() else {
                    panic!()
                };
                assert!(empty.next().is_none());
            }
        } else {
            let RowExpr::Fixed(mut empty, _) = g.inspect(latent, work).unwrap() else {
                panic!()
            };
            assert!(empty.next().is_none());
        }
        ty = result;
    }
    match case {
        "leaf" => {
            assert_eq!(b.allocation.rows, 2);
            assert_eq!(g.constraints().len(), 1);
            assert!(g.joins().is_empty());
            let Expression::Group(child) = def.body.kind() else {
                panic!()
            };
            assert_eq!(
                a.fact(child).unwrap().judgment,
                a.fact(def.body).unwrap().judgment
            );
        }
        "partial" | "independent" => {
            let param = a.parameters(b.id).unwrap()[1];
            let Shape::Arrow { latent, .. } = g.resolve(param.ty, work).unwrap().1 else {
                panic!()
            };
            assert!(matches!(g.inspect(latent, work), Ok(RowExpr::Unknown)));
            let mut last = None;
            let mut count = 0;
            for (p, _) in a
                .definitions()
                .filter(|(d, _)| matches!(d.binder.value.as_deref(), Some("q" | "r")))
            {
                let Expression::Apply(name, _) = p.body.kind() else {
                    panic!()
                };
                let id = a.fact(name).unwrap().reference.unwrap();
                let mut pin = None;
                g.correspondence(id, work)
                    .unwrap()
                    .visit(|m| {
                        if let Mapping::Equality(eq) = m {
                            if eq.pin {
                                assert_eq!(eq.declaration, b.id);
                                assert_eq!(eq.instance.id, id);
                                assert_eq!(eq.original.origin.span, *def.pure.as_ref().unwrap());
                                pin = Some(eq.replayed.unwrap().left);
                            }
                        }
                    })
                    .unwrap();
                let endpoint = pin.unwrap();
                assert_ne!(Some(endpoint), last);
                last = Some(endpoint);
                count += 1;
            }
            assert_eq!(count, if case == "partial" { 1 } else { 2 });
        }
        "construct" | "delay" => {
            let mut stages = a.stages(main).unwrap();
            let (_, first) = stages.next().unwrap();
            let (_, last) = stages.next().unwrap();
            assert_eq!(first.result, last.callee);
            assert_ne!(first.latent, last.latent);
            effects(g, first.result.evaluation, work, &[]);
            effects(g, last.latent, work, &["output"]);
            effects(g, last.result.evaluation, work, &["output"]);
            let Expression::Apply(name, _) = main.kind() else {
                panic!()
            };
            let call = a.fact(name).unwrap().reference.unwrap();
            let join = g.joins().iter().find(|j| j.result == first.effect).unwrap();
            assert_eq!(join.right.source(), JoinSource::Call(call));
        }
        "supply" => {
            let part = a
                .definitions()
                .find(|(d, _)| d.binder.value.as_deref() == Some("part"))
                .unwrap()
                .0;
            effects(
                g,
                a.fact(part.body).unwrap().judgment.evaluation,
                work,
                &["input"],
            );
            effects(g, a.fact(main).unwrap().judgment.evaluation, work, &[]);
        }
        "poly" => {
            let Expression::Let(initial, tail) = main.kind() else {
                panic!()
            };
            let mut last = None;
            for (expr, input) in [(initial.body, Shape::I32), (tail, Shape::Unit)] {
                let Expression::Apply(name, _) = expr.kind() else {
                    panic!()
                };
                let id = a.fact(name).unwrap().reference.unwrap();
                let mut stages = a.stages(expr).unwrap();
                let first = stages.next().unwrap().1;
                let final_stage = stages.next().unwrap().1;
                let Shape::Arrow { argument, .. } = g.resolve(first.callee.ty, work).unwrap().1
                else {
                    panic!()
                };
                let Shape::Arrow { latent, .. } = g.resolve(argument, work).unwrap().1 else {
                    panic!()
                };
                assert_eq!(g.resolve(final_stage.argument.ty, work).unwrap().1, input);
                if let Some((prior, row)) = last {
                    assert_ne!(prior, id);
                    assert_ne!(row, latent);
                }
                last = Some((id, latent));
                let mut found = false;
                g.correspondence(id, work)
                    .unwrap()
                    .visit(|m| {
                        if let Mapping::Equality(eq) = m {
                            if eq.pin {
                                assert_eq!(eq.replayed.unwrap().left, final_stage.latent);
                                found = true;
                            }
                        }
                    })
                    .unwrap();
                assert!(found);
            }
        }
        _ => {}
    }
}
