use super::*;
use crate::{
    faults::TRIAL,
    ir,
    types::{JoinSource, Planning, Shape},
};

#[test]
fn map_observation_is_ordered_allocation_free_and_ir_unsupported() {
    let source = "let table = {\"é\": 1, \"e\u{301}\": 2} let main () = let _ = table in ()";
    let foreign = parse_file(source).unwrap();
    for planner in [Planning::Full, Planning::Guarded] {
        let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
        TRIAL.set(Some((0, 0)));
        for expr in foreign.expressions() {
            assert!(a.map(expr).is_none());
        }
        let mut seen = 0;
        for expr in a.file().expressions() {
            let Expression::Map(entries) = expr.kind() else {
                assert!(a.map(expr).is_none());
                continue;
            };
            seen += 1;
            let fact = a.fact(expr).unwrap();
            let mut items = a.map(expr).unwrap();
            assert_eq!(items.len(), entries.len());
            let mut prefix = None;
            for _ in 0..entries.len() {
                let item = items.next().unwrap();
                assert_eq!(item.judgment, a.fact(item.value).unwrap().judgment);
                assert_eq!(item.effect, a.effect(item.value).unwrap());
                if let Some(previous) = prefix {
                    let JoinSource::Join { index, .. } = item.prefix.source() else {
                        panic!()
                    };
                    let join = &a.graph().joins()[index as usize];
                    assert_eq!(join.left, previous);
                    assert_eq!(join.right, item.effect);
                } else {
                    assert_eq!(item.prefix, item.effect);
                }
                prefix = Some(item.prefix);
            }
            assert!(items.next().is_none());
            if entries.is_empty() {
                assert!(prefix.is_none());
            } else {
                assert_eq!(prefix, Some(fact.effect));
            }
        }
        assert!(seen > 0);
        assert_eq!(TRIAL.take().unwrap().0, 0);
        let map = a
            .file()
            .expressions()
            .find(|e| matches!(e.kind(), Expression::Map(..)))
            .unwrap();
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(origin)) if origin.span == map.span()
        ));
        let fact = a.fact(map).unwrap();
        let Shape::Map(_) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1 else {
            panic!()
        };
    }
}
