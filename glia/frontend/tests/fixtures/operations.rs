//! Assertions shared by native tests and the ordinary P3 guest.
use glia_frontend::{
    analysis::Analysis,
    types::{Graph, Join, JoinOperand, JoinSource, Row, RowExpr, Shape},
    Expr, Expression,
};

fn join(graph: &Graph, operand: JoinOperand) -> &Join {
    graph.joins().iter().find(|j| j.result == operand).unwrap()
}

fn fixed(graph: &Graph, row: Row, work: &mut u32, names: &[(&str, Option<&str>)]) {
    let RowExpr::Fixed(labels, _) = graph.inspect(row, work).unwrap() else {
        panic!("expected fixed row")
    };
    let mut count = 0;
    for label in labels {
        assert!(names.contains(&(label.name(), label.argument())));
        count += 1;
    }
    assert_eq!(count, names.len());
}

fn output(graph: &Graph, row: Row, work: &mut u32) {
    fixed(graph, row, work, &[("output", None)]);
}

fn nested(a: &Analysis<'_>, outer: Expr<'_>, work: &mut u32, typed: bool) {
    let graph = a.graph();
    let Expression::Perform(_, group) = outer.kind() else {
        panic!()
    };
    let Expression::Group(inner) = group.kind() else {
        panic!()
    };
    let read = a.performed(inner).unwrap();
    let write = a.performed(outer).unwrap();
    assert!(a.performed(group).is_none());
    assert_eq!(graph.joins().len(), 2);
    assert_eq!(graph.joins()[0].result, read.effect);
    assert_eq!(graph.joins()[1].result, write.effect);
    assert_eq!(graph.joins()[1].left, read.effect);
    assert_eq!(read.result, write.argument);
    assert_ne!(read.declaration, write.declaration);
    assert_eq!(graph.resolve(write.result.ty, work).unwrap().1, Shape::Unit);
    for (expr, fact) in [(inner, read), (outer, write)] {
        let Expression::Perform(name, arg) = expr.kind() else {
            panic!()
        };
        let op = a.operation(fact.declaration).unwrap();
        assert_eq!(
            op.name.module.as_ref().unwrap().value,
            name.module.as_ref().unwrap().value
        );
        assert_eq!(op.name.member.value, name.member.value);
        assert_eq!(fact.argument, a.fact(arg).unwrap().judgment);
        assert_eq!(fact.result, a.fact(expr).unwrap().judgment);
        assert_eq!(fact.span, expr.span());
        let j = join(graph, fact.effect);
        assert_eq!(j.left.row(), fact.argument.evaluation);
        assert_eq!(j.right.row(), fact.declared);
        assert_eq!(j.result.row(), fact.result.evaluation);
        let RowExpr::Fixed(_, origin) = graph.inspect(fact.declared, work).unwrap() else {
            panic!()
        };
        assert_eq!(origin.source, a.revision());
        assert_eq!(origin.span, expr.span());
        assert_eq!(origin, &j.origin);
    }
    let RowExpr::Union(first, second, _) = graph.inspect(write.result.evaluation, work).unwrap()
    else {
        panic!()
    };
    assert_eq!((first, second), (read.declared, write.declared));
    let input = graph.resolve(write.argument.ty, work).unwrap().1;
    if typed {
        let Shape::Option(byte) = input else { panic!() };
        assert_eq!(graph.resolve(byte, work).unwrap().1, Shape::Byte);
        fixed(
            graph,
            first,
            work,
            &[
                ("input", None),
                ("suspend", None),
                ("fail", Some("ReadError")),
            ],
        );
        fixed(
            graph,
            second,
            work,
            &[("output", None), ("fail", Some("WriteError"))],
        );
    } else {
        assert_eq!(input, Shape::I32);
        fixed(graph, first, work, &[("input", None)]);
        output(graph, second, work);
    }
}

fn callbacks(a: &Analysis<'_>, main: Expr<'_>, work: &mut u32) {
    let graph = a.graph();
    let Expression::Let(pure, tail) = main.kind() else {
        panic!()
    };
    let Expression::Let(ignored, writing) = tail.kind() else {
        panic!()
    };
    fixed(
        graph,
        a.fact(ignored.body).unwrap().judgment.evaluation,
        work,
        &[],
    );
    let [none, some] = graph.constraints() else {
        panic!()
    };
    assert_ne!(none.left, some.left);
    for (expr, eq, input) in [(pure.body, none, Shape::I32), (writing, some, Shape::Unit)] {
        let mut stages = a.stages(expr).unwrap();
        let (callback, first) = stages.next().unwrap();
        let (_, second) = stages.next().unwrap();
        fixed(graph, first.result.evaluation, work, &[]);
        assert_eq!(first.result, second.callee);
        assert_eq!(graph.resolve(second.argument.ty, work).unwrap().1, input);
        assert_eq!(eq.origin.span, callback.span());
        assert_eq!(second.latent, eq.left);
        assert_eq!(second.result.evaluation, eq.left);
    }
    fixed(graph, none.right, work, &[]);
    output(graph, some.right, work);
    let RowExpr::Union(l, r, _) = graph
        .inspect(a.fact(main).unwrap().judgment.evaluation, work)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!((l, r), (none.left, some.left));
}

fn partial(a: &Analysis<'_>, main: Expr<'_>, work: &mut u32) {
    let graph = a.graph();
    let Expression::Let(write, tail) = main.kind() else {
        panic!()
    };
    let Expression::Let(first, last) = tail.kind() else {
        panic!()
    };
    let (arg, setup) = a.stages(write.body).unwrap().next().unwrap();
    fixed(graph, setup.latent, work, &[]);
    let input = a.fact(arg).unwrap().judgment.evaluation;
    assert_eq!(setup.result.evaluation, input);
    fixed(graph, input, work, &[("input", None)]);
    let Shape::Arrow { latent, .. } = graph.resolve(setup.result.ty, work).unwrap().1 else {
        panic!()
    };
    output(graph, latent, work);
    for call in [first.body, last] {
        let (_, invoke) = a.stages(call).unwrap().next().unwrap();
        fixed(graph, invoke.callee.evaluation, work, &[]);
        assert_eq!(invoke.result.evaluation, latent);
    }
    let RowExpr::Union(l, r, _) = graph
        .inspect(a.fact(main).unwrap().judgment.evaluation, work)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!((l, r), (input, latent));
}

// Distinguish construction order from the runtime output expected by M1.
fn order(a: &Analysis<'_>, main: Expr<'_>, work: &mut u32) {
    let g = a.graph();
    let mut stages = a.stages(main).unwrap();
    let (_, start) = stages.next().unwrap();
    let (two, middle) = stages.next().unwrap();
    let (four, last) = stages.next().unwrap();
    assert_eq!(start.result, middle.callee);
    assert_eq!(middle.result, last.callee);
    output(g, start.latent, work);
    output(g, middle.latent, work);
    fixed(g, last.latent, work, &[]);
    for (prior, arg, stage) in [(start, two, middle), (middle, four, last)] {
        let Expression::Group(call) = arg.kind() else {
            panic!()
        };
        let (_, mark) = a.stages(call).unwrap().next().unwrap();
        output(g, mark.latent, work);
        let invocation = join(g, stage.effect);
        let inputs = join(g, invocation.left);
        assert_eq!(inputs.left, prior.effect);
        assert_eq!(inputs.right, mark.effect);
        assert_eq!(invocation.right.row(), stage.latent);
        assert_eq!(stage.result.evaluation, invocation.result.row());
    }
    assert_eq!(last.result, a.fact(main).unwrap().judgment);
}

pub fn check(a: &Analysis<'_>, case: &str, work: &mut u32) -> &'static str {
    let main = a.file().definitions().next_back().unwrap().body;
    match case {
        "nested" | "typed" => {
            nested(a, main, work, case == "typed");
            if case == "typed" {
                "typed"
            } else {
                "nested_ops"
            }
        }
        "callbacks" => {
            callbacks(a, main, work);
            "callbacks"
        }
        "partial" => {
            partial(a, main, work);
            "partial"
        }
        "returned" => {
            let g = a.graph();
            let mut stages = a.stages(main).unwrap();
            let (_, make) = stages.next().unwrap();
            let (arg, call) = stages.next().unwrap();
            fixed(g, make.result.evaluation, work, &[]);
            assert_eq!(make.result, call.callee);
            let Expression::Group(read) = arg.kind() else {
                panic!()
            };
            let read = a.performed(read).unwrap();
            let invoke = join(g, call.effect);
            assert_eq!(join(g, invoke.left).right, read.effect);
            let RowExpr::Union(l, r, _) = g.inspect(call.result.evaluation, work).unwrap() else {
                panic!()
            };
            assert_eq!((l, r), (read.declared, call.latent));
            fixed(g, l, work, &[("input", None)]);
            output(g, r, work);
            "returned"
        }
        "order" => {
            order(a, main, work);
            "order"
        }
        "direct" | "computed" | "left" | "right" => {
            writer(a, main, case, work);
            "writer"
        }
        _ => panic!(),
    }
}

// Resolve the producer through source identities before inspecting any rows.
// The two alternatives have identical signatures and use the same declaration.
fn writer(a: &Analysis<'_>, main: Expr<'_>, case: &str, work: &mut u32) {
    let graph = a.graph();
    let instance = |e| {
        graph
            .instance(a.fact(e).unwrap().reference.unwrap())
            .unwrap()
    };
    let Expression::Let(g, tail) = main.kind() else {
        panic!()
    };
    let Expression::Apply(maker, _) = g.body.kind() else {
        panic!()
    };
    let original = a.fact(g.body).unwrap().judgment.ty;
    let (call, ref_g, deferred) = match case {
        "direct" => {
            let Expression::Let(discard, call) = tail.kind() else {
                panic!()
            };
            let Expression::Apply(name, _) = call.kind() else {
                panic!()
            };
            (call, name, discard.body)
        }
        "computed" => {
            let Expression::Apply(group, _) = tail.kind() else {
                panic!()
            };
            let Expression::Group(local) = group.kind() else {
                panic!()
            };
            let Expression::Let(discard, name) = local.kind() else {
                panic!()
            };
            (tail, name, discard.body)
        }
        _ => {
            let Expression::Let(ret, call) = tail.kind() else {
                panic!()
            };
            let Expression::Apply(name, _) = call.kind() else {
                panic!()
            };
            let mut stages = a.stages(call).unwrap();
            let (_, first) = stages.next().unwrap();
            let (arg, last) = stages.next().unwrap();
            assert_eq!(first.result, last.callee);
            assert_eq!(first.result.ty, original);
            assert_eq!(Some(instance(name).binding), a.fact(tail).unwrap().binding);
            let mut captured = false;
            graph
                .correspondence(instance(name).id, work)
                .unwrap()
                .nested(|i, _| captured |= i.id == instance(ret.body).id)
                .unwrap();
            assert!(captured);
            let Expression::Group(local) = arg.kind() else {
                panic!()
            };
            let Expression::Let(discard, _) = local.kind() else {
                panic!()
            };
            (call, ret.body, discard.body)
        }
    };
    assert_eq!(Some(instance(ref_g).binding), a.fact(main).unwrap().binding);
    assert_eq!(instance(ref_g).ty, original);
    let selected = instance(maker);
    let mut writers = a.definitions().take(2).map(|(def, b)| {
        let Expression::Let(k, returned) = def.body.kind() else {
            panic!()
        };
        assert_eq!(
            Some(instance(returned).binding),
            a.fact(def.body).unwrap().binding
        );
        (b.id, instance(returned).id, a.performed(k.body).unwrap())
    });
    let left = writers.next().unwrap();
    let right = writers.next().unwrap();
    assert_eq!(left.2.declaration, right.2.declaration);
    assert_ne!(left.2.span, right.2.span);
    let chosen = if left.0 == selected.binding {
        left
    } else {
        assert_eq!(right.0, selected.binding);
        right
    };
    let expected = if matches!(case, "direct" | "left") {
        "perform IO::write_i32 7"
    } else {
        "perform IO::write_i32 8"
    };
    assert_eq!(&a.source()[chosen.2.span.clone()], expected);
    let mut nested = false;
    graph
        .correspondence(selected.id, work)
        .unwrap()
        .nested(|i, _| nested |= i.id == chosen.1)
        .unwrap();
    assert!(nested);
    let mut found = false;
    graph
        .correspondence(chosen.1, work)
        .unwrap()
        .joins(|j, _, _| found |= j.result == chosen.2.effect)
        .unwrap();
    assert!(found);

    // Check the separate semantic relation and direct vs indirect call links.
    for (_, _, op) in [left, right] {
        output(graph, op.declared, work);
    }
    let (_, delay) = a.stages(deferred).unwrap().next().unwrap();
    fixed(graph, delay.result.evaluation, work, &[]);
    let (root, shape) = graph.resolve(original, work).unwrap();
    assert_ne!(root, original);
    let Shape::Arrow { latent, .. } = shape else {
        panic!()
    };
    let [eq] = graph.constraints() else { panic!() };
    assert_eq!(eq.left, latent);
    assert_eq!(eq.right, chosen.2.declared);
    assert!(matches!(graph.inspect(latent, work), Ok(RowExpr::Unknown)));
    let (_, stage) = a.stages(call).unwrap().next_back().unwrap();
    assert_eq!(stage.callee.ty, original);
    let invoked = join(graph, stage.effect).right;
    if case == "direct" {
        assert_eq!(invoked.source(), JoinSource::Call(instance(ref_g).id));
        assert_eq!(stage.latent, chosen.2.declared);
    } else {
        assert_eq!(invoked.source(), JoinSource::Row);
        assert_eq!(stage.latent, latent);
    }
    assert_eq!(stage.result.evaluation, stage.latent);
}
