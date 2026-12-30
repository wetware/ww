//! Compare construction independently of capture planning and replay.
use super::*;
use crate::types::{JoinSource, Mapping, RowExpr, Shape, Ty};

// InstanceIds are opaque and include the transaction birth. Identify a use by
// its exact source occurrence in the common parse, including after rollback.
fn occurrence(tables: &Tables, id: InstanceId) -> usize {
    tables
        .facts
        .iter()
        .position(|f| f.unwrap().reference == Some(id))
        .unwrap()
}

fn translate(c: &mut Conflict, from: &Tables, to: &Tables) {
    let instance = |id| to.facts[occurrence(from, id)].unwrap().reference.unwrap();
    for step in &mut c.absence {
        let pin = step.pin.as_mut().and_then(|p| p.replay.as_mut());
        for r in step.replay.iter_mut().chain(pin) {
            r.instance = instance(r.instance);
            if let Some(d) = &mut r.derivation {
                d.instance = instance(d.instance);
            }
            for id in [&mut r.binding, &mut r.declaration] {
                let slot = id.index as usize;
                if let Some(entry) = from.ordinary.get(slot) {
                    assert_eq!(*id, entry.id);
                    *id = to.ordinary[slot].id;
                    continue;
                }
                let i = slot.checked_sub(from.ordinary.len()).unwrap();
                assert_eq!(*id, from.binding(*id).unwrap().id);
                *id = to.bindings[i].id;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Row,
    Join(u32),
    Call(usize),
}

#[derive(Debug, PartialEq, Eq)]
enum Event<'a> {
    Join(&'a Origin, [Source; 3]),
    Use(usize, u32, u32),
    Nested(usize, Span),
    Position(Source, usize, usize),
    Substitution(usize, usize),
    Obligation(usize, u32, usize, &'a Origin, bool, Option<&'a Origin>),
    Equation(&'a Origin),
    Type(usize, std::mem::Discriminant<Shape>),
    Product(usize, usize),
    Variable(usize),
    Fixed(&'a Origin, &'a crate::types::Label),
    Difference(&'a Origin),
    EndEffect,
}

// Compare type sharing and ordered effect leaves, independent of physical
// row offsets. Empty constants may replace entire empty union subtrees.
fn observe<'a>(g: &'a Graph, t: &Tables) -> Vec<Event<'a>> {
    let mut out = Vec::new();
    let mut types = Vec::<Ty>::new();
    let mut ty = |id| ordinal(&mut types, id);
    let mut variables = Vec::new();
    let mut effect = |out: &mut Vec<Event<'a>>, row| {
        let mut pending = vec![row];
        while let Some(r) = pending.pop() {
            match g.inspect(r, &mut 1024).unwrap() {
                RowExpr::Unknown => out.push(Event::Variable(ordinal(&mut variables, r))),
                RowExpr::Fixed(labels, origin) => {
                    out.extend(labels.map(|l| Event::Fixed(origin, l)))
                }
                RowExpr::Union(a, b, _) => pending.extend([b, a]),
                RowExpr::Difference(a, b, site) => {
                    out.push(Event::Difference(site));
                    pending.extend([b, a]);
                }
            }
        }
        out.push(Event::EndEffect);
    };
    let source = |operand: JoinOperand| match operand.source() {
        JoinSource::Row => Source::Row,
        JoinSource::Join { index, .. } => Source::Join(index),
        JoinSource::Call(id) => Source::Call(occurrence(t, id)),
    };
    for j in g.joins() {
        out.push(Event::Join(
            &j.origin,
            [j.left, j.right, j.result].map(source),
        ));
    }
    let mut work = 1 << 21;
    for fact in t.facts.iter().flatten() {
        let (root, shape) = g.resolve(fact.judgment.ty, &mut work).unwrap();
        out.push(Event::Type(ty(root), std::mem::discriminant(&shape)));
        effect(&mut out, fact.judgment.evaluation);
        if let Shape::Arrow { latent, .. } = shape {
            effect(&mut out, latent);
        }
        if let Shape::Pair(left, right) = shape {
            out.push(Event::Product(
                ty(g.resolve(left, &mut work).unwrap().0),
                ty(g.resolve(right, &mut work).unwrap().0),
            ));
        }
        if let Some(id) = fact.reference {
            let ins = g.instance(id).unwrap();
            let mut view = g.correspondence(id, &mut work).unwrap();
            out.push(Event::Use(
                occurrence(t, id),
                ins.binding.index,
                view.declaration().index,
            ));
            view.nested(|u, r| out.push(Event::Nested(occurrence(t, u.id), r)))
                .unwrap();
            view.joins(|j, u, e| out.push(Event::Position(source(j.result), u, e)))
                .unwrap();
            view.visit(|m| match m {
                Mapping::Type {
                    original, fresh, ..
                } => out.push(Event::Substitution(ty(original), ty(fresh))),
                Mapping::Equality(e) => out.push(Event::Obligation(
                    occurrence(t, e.instance.id),
                    e.declaration.index,
                    e.ordinal,
                    &e.original.origin,
                    e.pin,
                    e.replayed.map(|x| &x.origin),
                )),
                Mapping::Row { .. } | Mapping::RemovedRow { .. } => {}
            })
            .unwrap();
        }
    }
    for s in &t.stages {
        effect(&mut out, s.latent);
        effect(&mut out, s.result.evaluation);
    }
    for e in g.constraints() {
        out.push(Event::Equation(&e.origin));
        effect(&mut out, e.left);
        effect(&mut out, e.right);
    }
    out
}

fn ordinal<T: Eq>(items: &mut Vec<T>, item: T) -> usize {
    items.iter().position(|x| x == &item).unwrap_or_else(|| {
        items.push(item);
        items.len() - 1
    })
}

pub(super) fn compare_construction(
    graph: fn() -> Graph,
    planner: Planning,
    src: &str,
) -> Option<Conflict> {
    let file = parse_file(src).unwrap();
    let (a, t, expected) = trial(graph(), planner, src, &file, Retention::Conservative);
    let (b, u, mut actual) = trial(graph(), planner, src, &file, Retention::ClosedFirstOrder);
    assert_eq!(t.retention_work, 0);
    assert_eq!(u.retention_work > 0, file.arena.has_pure);
    if let Some(c) = &mut actual {
        translate(c, &u, &t);
    }
    assert_eq!(expected, actual, "{src}");
    if expected.is_none() {
        assert_eq!(observe(&a, &t), observe(&b, &u), "{src}");
    }
    expected
}

#[test]
fn disconnected_wrappers_leave_later_proofs_intact() {
    // Drop six physical rows before the competing declarations, so comparing
    // proofs cannot pass just because the classifier declined the whole file.
    let chain = "let root x = x let mid x = root x let last x = mid x";
    for (_, src, verdict) in cases::cases() {
        let src = format!("{chain} let terminal () !pure = last () {src}");
        assert_eq!(compare_policies(&src).is_none(), verdict == "ok", "{src}");
        // The tentative tables remain inspectable here even on a failed commit.
        let (_, tables, _) = trial(
            Graph::default(),
            Planning::Guarded,
            &src,
            &parse_file(&src).unwrap(),
            Retention::ClosedFirstOrder,
        );
        let rows: Vec<_> = tables
            .bindings
            .iter()
            .filter(|b| b.top_level)
            .take(4)
            .map(|b| b.allocation.rows)
            .collect();
        assert_eq!(rows, [0, 0, 0, 3], "{src}");
    }
    let src = format!(
        "let w () = perform Trace::emit 7 {chain}
        let id x = x let f () = id () let h = id f
        let bad k = let _ = k f in let _ = k w in k h
        let main () !pure = ()"
    );
    let conflict = compare_policies(&src).unwrap();
    // Compact replay without isolation selects w instead.
    assert_eq!(&src[conflict.primary.span], "h");
}

#[test]
fn terminal_annotations_keep_every_join_binary() {
    let source = "let id x = x let f x = id x let g x = f x
        let h x !pure = f (g x) let main () !pure = g ()";
    assert!(compare_policies(source).is_none());
    for planning in [Planning::Full, Planning::Guarded] {
        let old = analyze_with_planning(source, 1, &mut (1 << 21), planning).unwrap();
        assert_eq!(old.retention_work(), 0);
        assert!(old.graph().joins().iter().all(|j| j.identity.is_none()));
        let new = analyze_with_retention(
            source,
            1,
            None,
            &mut (1 << 21),
            planning,
            Retention::ClosedFirstOrder,
        )
        .unwrap();
        assert!(new.retention_work() > 0);
        let empty = new.graph().initializer(new.entry()).unwrap().0.evaluation;
        let joins = new.graph().joins();
        assert_eq!(joins.len(), 10);
        for j in &joins[..4] {
            assert!(j.identity.is_some());
            assert_eq!([j.left.row(), j.right.row(), j.result.row()], [empty; 3]);
        }
        for j in &joins[4..] {
            assert!(j.identity.is_none());
            assert!(matches!(
                new.graph().inspect(j.result.row(), &mut 1).unwrap(),
                RowExpr::Union(..)
            ));
        }
        assert_eq!(new.graph().constraints().len(), 2);
    }
}

#[test]
fn later_uses_can_block_the_entire_chain() {
    for late in [
        "let a = wrapperA",
        "let _ = wrapperA",
        "let wrapperA = func x -> x",
        "let shadow wrapperA = wrapperA ()",
        "let inner x = let h () !pure = wrapperA x in h",
        "let later f = f wrapperA",
        "let later = wrapperA (func () -> ())",
        "let p x !pure = wrapperA x let later x = p x",
        "let both k = let _ = k wrapperA in k id",
        // The first eight bytes collide. Even a shadowed name or a key
        // collision may connect an otherwise independent group.
        "let wrapperAB = 0",
    ] {
        let src = format!("let id x = x let wrapperA x = id x {late} let main () !pure = ()");
        assert!(compare_policies(&src).is_none(), "{src}");
        let a = analyze_with_retention(
            &src,
            1,
            None,
            &mut (1 << 21),
            Planning::Guarded,
            Retention::ClosedFirstOrder,
        )
        .unwrap();
        assert!(a.retention_work() > 0);
        assert!(
            a.graph().joins().iter().all(|j| j.identity.is_none()),
            "{src}"
        );
    }
}

#[test]
fn classification_never_authorizes_a_name_or_an_argument() {
    for src in [
        "let f x = missing x let main () !pure = ()",
        "let f x = later x let later x = x let main () !pure = ()",
        // Matching eight-byte keys are insufficient for lookup.
        "let wrapperA x = x let main () !pure = wrapperAB ()",
        "let unit () = () let f x = unit x let main () !pure = f 7",
    ] {
        for planner in [Planning::Guarded, Planning::Full] {
            let check = |retention| {
                analyze_with_retention(src, 1, None, &mut (1 << 21), planner, retention)
                    .err()
                    .unwrap()
            };
            let expected = check(Retention::Conservative);
            assert!(matches!(
                expected,
                Failure::Unresolved(_) | Failure::Mismatch { .. }
            ));
            assert_eq!(check(Retention::ClosedFirstOrder), expected);
        }
    }
}

#[test]
fn pair_construction_matches_full_replay() {
    use super::super::pair_tests::cases as products;
    for (name, src, _) in products::matrix() {
        compare_source(name, &src, products::PRELUDE, Selection::Empty);
    }
}

#[test]
fn projection_matrix_matches_full_replay() {
    use super::super::projection_tests::{cases, declarations};
    let mut selected = declarations();
    assert_eq!(cases::cases().count(), 37);
    for _ in 0..2 {
        for (name, src, _) in cases::cases().chain(cases::controls()) {
            let inventory = match name {
                "empty" | "unselected" => &selected[..0],
                "unused-first" => &selected[..1],
                "unused-second" => &selected[1..],
                _ => &selected[..],
            };
            compare_source(name, src, cases::PRELUDE, Selection::Projections(inventory));
        }
        selected.reverse();
    }
}

fn compare_source(name: &str, src: &str, prelude: &str, selection: Selection<'_>) {
    let file = parse_file(src).unwrap();
    let run = |g, p, r| trial_with(g, p, src, &file, r, prelude, selection);
    let baseline = run(Graph::reference(), Planning::Full, Retention::Conservative);
    for policy in [
        Graph::reference,
        Graph::factoring,
        Graph::summarizing,
        Graph::covering,
        Graph::endpoints,
    ] {
        for planner in [Planning::Full, Planning::Guarded] {
            for retention in [Retention::Conservative, Retention::ClosedFirstOrder] {
                match (&baseline, run(policy(), planner, retention)) {
                    (Err(a), Err(b)) => {
                        assert_eq!(a.observation(), b.observation(), "{name}");
                        assert_eq!(*a, b, "{name}");
                    }
                    (Ok((a, t, None)), Ok((b, u, None))) => {
                        assert_eq!(observe(a, t), observe(&b, &u), "{name}");
                    }
                    (Ok((_, t, Some(a))), Ok((_, u, Some(mut b)))) => {
                        translate(&mut b, &u, t);
                        assert_eq!(a.evidence(), b.evidence(), "{name}");
                        assert_eq!(*a, b, "{name}");
                    }
                    _ => panic!("verdict changed for {name}"),
                }
            }
        }
    }
}

#[test]
fn ordinary_matrix_matches_full_replay() {
    use super::super::ordinary_tests::{cases, checks};
    for c in cases::matrix().chain(cases::controls()).chain(cases::m1()) {
        if c.expected == "Parse" {
            assert!(crate::parse_file(c.source).is_err());
            continue;
        }
        let (items, n) = checks::inventory(c.profile);
        compare_source(c.id, c.source, c.prelude, Selection::Ordinary(&items[..n]));
    }
}
