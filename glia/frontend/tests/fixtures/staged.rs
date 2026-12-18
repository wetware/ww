//! Shared native and ordinary Cell checks for apply.glia.
use glia_frontend::{
    analysis::Analysis,
    types::{JoinSource, RowExpr, Shape, Ty},
    Expr, Expression,
};

pub fn check(a: &Analysis<'_>, work: &mut u32) {
    let graph = a.graph();
    let mut defs = a.definitions();
    let (apply, helper) = defs.next().unwrap();
    let (id, identity) = defs.next().unwrap();
    let (main, _) = defs.next().unwrap();
    let [f, x] = a.parameters(helper.id).unwrap() else {
        panic!()
    };
    let instance = |expr: Expr<'_>| {
        graph
            .instance(a.fact(expr).unwrap().reference.unwrap())
            .unwrap()
    };
    let Expression::Apply(callback, args) = apply.body.kind() else {
        panic!()
    };
    assert_eq!(Some(instance(callback).binding), f.binding);
    assert_eq!(
        Some(instance(args.iter().next().unwrap()).binding),
        x.binding
    );
    let params = a.literal_parameters(id.body).unwrap();
    assert_eq!(a.parameters(identity.id).unwrap(), params);
    let Expression::Func(_, value) = id.body.kind() else {
        panic!()
    };
    assert_eq!(Some(instance(value).binding), params[0].binding);
    let arrow = |ty: Ty, work: &mut u32| {
        let Shape::Arrow {
            argument,
            latent,
            result,
        } = graph.resolve(ty, work).unwrap().1
        else {
            panic!()
        };
        (argument, latent, result)
    };
    let empty = |row, work: &mut u32| {
        let RowExpr::Fixed(mut labels, _) = graph.inspect(row, work).unwrap() else {
            panic!()
        };
        assert!(labels.next().is_none());
    };
    let (arg, construction, partial) = arrow(graph.initializer(helper.id).unwrap().0.ty, work);
    empty(construction, work);
    let (input, callback_row, output) = arrow(arg, work);
    let (param, body_row, result) = arrow(partial, work);
    assert_eq!((input, callback_row, output), (param, body_row, result));
    assert!(matches!(
        graph.inspect(body_row, work),
        Ok(RowExpr::Unknown)
    ));
    empty(a.fact(id.body).unwrap().judgment.evaluation, work);
    let Expression::Let(discard, tail) = main.body.kind() else {
        panic!()
    };
    let mut previous = None;
    assert_eq!(graph.constraints().len(), 2);
    for ((call, expected), eq) in [(discard.body, Shape::I32), (tail, Shape::Unit)]
        .into_iter()
        .zip(graph.constraints())
    {
        let Expression::Apply(name, _) = call.kind() else {
            panic!()
        };
        let mut stages = a.stages(call).unwrap();
        assert_eq!(stages.len(), 2);
        let (fun, first) = stages.next().unwrap();
        let (value, last) = stages.next().unwrap();
        let helper_use = instance(name);
        let id_use = instance(fun);
        assert_eq!(helper_use.binding, helper.id);
        assert_eq!(id_use.binding, identity.id);
        assert_eq!(first.callee, a.fact(name).unwrap().judgment);
        assert_eq!(first.argument, a.fact(fun).unwrap().judgment);
        assert_eq!(first.result, last.callee);
        assert_eq!(last.argument, a.fact(value).unwrap().judgment);
        assert_eq!(last.result, a.fact(call).unwrap().judgment);
        assert_eq!(first.span, call.span().start..fun.span().end);
        assert_eq!(last.span, call.span());
        empty(first.latent, work);
        empty(first.result.evaluation, work);
        let (argument, latent, result) = arrow(first.result.ty, work);
        assert_eq!(graph.resolve(argument, work).unwrap().1, expected);
        assert_eq!(graph.resolve(result, work).unwrap().1, expected);
        assert_eq!(last.result.ty, result);
        assert_eq!(last.latent, latent);
        assert_eq!(last.result.evaluation, latent);
        assert_eq!(eq.origin.span, fun.span());
        assert_eq!(eq.left, latent);
        empty(eq.right, work);
        let join = |effect| graph.joins().iter().find(|j| j.result == effect).unwrap();
        assert_eq!(
            join(first.effect).right.source(),
            JoinSource::Call(helper_use.id)
        );
        assert_eq!(join(last.effect).right.source(), JoinSource::Row);
        assert_eq!(join(join(last.effect).left).left, first.effect);
        if let Some((h, i, r)) = previous {
            assert_ne!(helper_use.id, h);
            assert_ne!(id_use.id, i);
            assert_ne!(latent, r);
        }
        previous = Some((helper_use.id, id_use.id, latent));
    }
    assert_eq!(a.stage_count(), 5);
    assert_eq!(
        graph
            .resolve(a.fact(main.body).unwrap().judgment.ty, work)
            .unwrap()
            .1,
        Shape::Unit
    );
}

/// Check nested.glia without relying on type equality to prove evaluation order.
pub fn nested(a: &Analysis<'_>, work: &mut u32) {
    let graph = a.graph();
    let mut defs = a.file().definitions();
    let run = defs.next().unwrap();
    let main = defs.next().unwrap();
    let mut outer = a.stages(run.body).unwrap();
    let (left, first) = outer.next().unwrap();
    let (right, second) = outer.next().unwrap();
    assert_eq!(first.result, second.callee);
    let mut joins = graph.joins().iter();
    for span in [
        "f ()",
        "g ()",
        "(f ()) (g ())",
        "g ()",
        "(f ()) (g ()) (g ())",
    ] {
        let inputs = joins.next().unwrap();
        let invocation = joins.next().unwrap();
        assert_eq!(&a.source()[inputs.origin.span.clone()], span);
        assert_eq!(inputs.origin, invocation.origin);
        assert_eq!(invocation.left, inputs.result);
    }
    assert_eq!(first.span.end, left.span().end);
    assert_eq!(second.span.end, right.span().end);
    assert_eq!(first.argument.evaluation, second.argument.evaluation);
    assert_ne!(first.latent, second.latent);
    let RowExpr::Union(inputs, call, _) = graph.inspect(second.result.evaluation, work).unwrap()
    else {
        panic!()
    };
    assert_eq!(call, second.latent);
    assert!(matches!(graph.inspect(inputs,work).unwrap(),
        RowExpr::Union(l,r,_) if l==first.result.evaluation && r==second.argument.evaluation));
    let mut stages = a.stages(main.body).unwrap();
    let (_, first) = stages.next().unwrap();
    let (_, second) = stages.next().unwrap();
    assert_eq!(first.result, second.callee);
    assert!(matches!(
        graph.resolve(first.result.ty, work).unwrap().1,
        Shape::Arrow { .. }
    ));
    assert_eq!(
        graph.resolve(second.result.ty, work).unwrap().1,
        Shape::Unit
    );
}
