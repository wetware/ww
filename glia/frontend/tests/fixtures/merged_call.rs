use glia_frontend::{
    analysis::Analysis,
    types::{JoinSource, RowExpr, Shape},
    Expression,
};

pub fn check(analysis: &Analysis<'_>, work: &mut u32) {
    let graph = analysis.graph();
    let main = analysis.file().definitions().next_back().unwrap();
    let Expression::Let(g, tail) = main.body.kind() else {
        panic!()
    };
    let Expression::Let(discard, call) = tail.kind() else {
        panic!()
    };
    let Expression::Apply(_, args) = discard.body.kind() else {
        panic!()
    };
    let Expression::Apply(callee, _) = call.kind() else {
        panic!()
    };
    let instance = |expr| {
        graph
            .instance(analysis.fact(expr).unwrap().reference.unwrap())
            .unwrap()
    };
    let passed = instance(args.iter().next().unwrap());
    let invoked = instance(callee);
    assert_ne!(passed.id, invoked.id);
    assert_eq!(passed.binding, invoked.binding);
    assert_eq!(passed.ty, invoked.ty);
    assert_eq!(invoked.ty, analysis.fact(g.body).unwrap().judgment.ty);

    // The expected callback of apply wins the merge against g.
    let (root, shape) = graph.resolve(invoked.ty, work).unwrap();
    assert_ne!(root, invoked.ty);
    let Shape::Arrow { latent, .. } = shape else {
        panic!()
    };
    let [eq] = graph.constraints() else { panic!() };
    assert_eq!(eq.origin, passed.origin);
    assert_eq!(eq.left, latent);
    assert_ne!(eq.right, latent);
    assert!(matches!(graph.inspect(latent, work), Ok(RowExpr::Unknown)));
    let RowExpr::Fixed(mut labels, _) = graph.inspect(eq.right, work).unwrap() else {
        panic!()
    };
    assert!(labels.next().is_none());

    let fact = analysis.fact(call).unwrap();
    let (_, app) = analysis.stages(call).unwrap().next().unwrap();
    assert_eq!(app.callee.ty, invoked.ty);
    let mut joins = graph
        .joins()
        .iter()
        .filter(|j| j.origin.span == call.span());
    let evaluated = joins.next().unwrap();
    let applied = joins.next().unwrap();
    assert!(joins.next().is_none());
    assert_eq!(evaluated.left.row(), app.callee.evaluation);
    assert_eq!(evaluated.right.row(), app.argument.evaluation);
    assert_eq!(applied.left, evaluated.result);
    assert_eq!(applied.right.source(), JoinSource::Call(invoked.id));
    assert_eq!(applied.right.row(), eq.right);
    assert_eq!(app.latent, eq.right);
    assert_eq!(fact.judgment.evaluation, eq.right);
}
