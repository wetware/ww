use super::*;
use crate::{types::Shape, Expression};

const TREE: &str = include_str!("../../../tests/fixtures/adt/tree.glia");
const PLAN_SOURCE: &str = include_str!("../../../tests/fixtures/adt/plan.glia");
const ITEM: &str = "type item<'x,'y,'z> { Item ('x,'y,'z,'x) } let main () = let (Item (a,b,c,d)) = Item (1,true,(),2) in let _ = a + d in c";

fn retry(a: &Analysis<'_>) {
    let mut work = u32::MAX;
    TRIAL.set(Some((0, 0)));
    let result = Program::build(a, &mut work);
    let requests = TRIAL.take().unwrap().0;
    let ir = result.unwrap();
    let cost = u32::MAX - work;
    assert!(matches!(
        Program::build(a, &mut (cost - 1)),
        Err(Failure::WorkLimit)
    ));
    for i in 1..=requests {
        TRIAL.set(Some((0, i)));
        let failed = Program::build(a, &mut { cost });
        TRIAL.set(None);
        assert!(matches!(failed, Err(Failure::Allocation)));
        let again = Program::build(a, &mut { cost }).unwrap();
        assert_eq!(again.nodes().len(), ir.nodes().len());
        assert_eq!(again.algebraic.fields.len(), ir.algebraic.fields.len());
        assert_eq!(
            again.algebraic.constructors.len(),
            ir.algebraic.constructors.len()
        );
    }
    eprintln!(
        "checked IR nodes={} patterns={} fields={} constructors={} work={cost} requests={requests}",
        ir.nodes.len(),
        ir.patterns.len(),
        ir.algebraic.fields.len(),
        ir.algebraic.constructors.len()
    );
}

#[test]
fn checked_families_specialize_and_retry() {
    for source in [TREE,PLAN_SOURCE,ITEM,
        "type one { Only } let main () = let Only = Only in ()",
        "type inner<'a> { Inner 'a } type outer<'a> { Outer inner<'a> } let main () = let Outer Inner x = Outer (Inner ()) in x",
        "type flip { Some None i32 } let main () = match None 2 { case Some -> () case None _ -> () }",
    ]{
        for planning in [Planning::Guarded, Planning::Full]{
            let a=analyze(source,Profile::Plain,planning);
            let mut work=100000;
            let ir=Program::build(&a,&mut work).unwrap();
            assert!(!ir.algebraic.constructors.is_empty());
            let plan = Plan::build(&ir,&mut work,PLAN);
            if source == TREE {
                assert!(matches!(plan, Err(specialize::Failure::Unsupported(_))));
            } else {
                emit_unlimited(&plan.unwrap(),EMIT).unwrap();
            }
            for constructor in &ir.algebraic.constructors {
                let id=constructor.id.declaration();
                let family=&ir.algebraic.declarations[id.ordinal() as usize];
                assert_eq!(family.id,id);
                assert!(family.constructor_by_id(constructor.id).is_some());
                assert_eq!(ir.graph.arguments(constructor.arguments).unwrap().len(),family.parameters.len());
            }
            if planning==Planning::Guarded {retry(&a);}
        }
    }
}

#[test]
fn tuple_order_pattern_binders_and_exact_prefixes() {
    let a = analyze(ITEM, Profile::Plain, Planning::Guarded);
    let ir = Program::build(&a, &mut 100000).unwrap();
    let tuple = a
        .file()
        .expressions()
        .find(|e| matches!(e.kind(), Expression::Tuple(_)))
        .unwrap();
    let Op::Tuple { start, len } = ir.node(Id(tuple.index())).op else {
        panic!()
    };
    assert_eq!((start, len), (0, 4));
    let fields = &ir.algebraic.fields;
    let mut prefix = a.effect(tuple).unwrap();
    for (field, token) in fields.iter().zip(["1", "true", "()", "2"]).rev() {
        let child = a.file().expressions().nth(field.expr.0).unwrap();
        assert_eq!(&ITEM[child.span()], token);
        assert_eq!(field.prefix, prefix);
        let right = a.effect(child).unwrap();
        if field.expr == fields[0].expr {
            assert_eq!(right, prefix);
        } else {
            let origin = Origin {
                source: 1,
                span: tuple.span().start..child.span().end,
            };
            let join =
                super::super::build::checked_join(ir.graph, prefix, &origin, prefix.row()).unwrap();
            assert_eq!(join.right, right);
            prefix = join.left;
        }
    }
    let pattern = ir
        .patterns
        .iter()
        .find(|p| matches!(p.kind, PatternKindIr::Constructor { .. }))
        .unwrap();
    let PatternKindIr::Constructor {
        site,
        payload: Some(index),
    } = pattern.kind
    else {
        panic!()
    };
    let use_site = &ir.algebraic.constructors[site as usize];
    let Shape::Nominal { declaration, .. } = ir.graph.resolve(pattern.ty, &mut 1000).unwrap().1
    else {
        panic!()
    };
    assert_eq!(use_site.id.declaration(), declaration);
    assert_eq!(
        ir.pattern(index).kind,
        PatternKindIr::Tuple { start: 0, len: 4 }
    );
    for (&index, name) in ir.algebraic.patterns.iter().zip(["a", "b", "c", "d"]) {
        let binding = a.binding(ir.pattern(index).binding.unwrap()).unwrap();
        assert_eq!(&ITEM[binding.span.clone()], name);
    }
}

#[test]
fn declared_options_use_checked_identity_and_match_keeps_arm_prefixes() {
    let src =
        "type alt { Some i32 None } let main () = match Some 1 {case Some n -> () case None -> ()}";
    let a = analyze(src, Profile::Plain, Planning::Full);
    let ir = Program::build(&a, &mut 10000).unwrap();
    let id = a.type_declarations()[0].constructor("Some").unwrap().id;
    let [first, second] = &ir.match_arms[..] else {
        panic!()
    };
    let PatternKindIr::Constructor {
        site,
        payload: Some(_),
    } = ir.pattern(first.pattern).kind
    else {
        panic!()
    };
    assert_eq!(ir.algebraic.constructors[site as usize].id, id);
    let node = ir
        .nodes()
        .iter()
        .find(|n| matches!(n.op, Op::Constructor { .. }))
        .unwrap();
    let Op::Constructor {
        site,
        payload: Some(arg),
    } = node.op
    else {
        panic!()
    };
    assert_eq!(ir.algebraic.constructors[site as usize].id, id);
    assert!(matches!(ir.node(arg).op, Op::Integer(1)));
    assert_ne!(first.effect, second.effect);
    let expr = a
        .file()
        .expressions()
        .find(|e| matches!(e.kind(), Expression::Match(..)))
        .unwrap();
    let Expression::Match(_, arms) = expr.kind() else {
        panic!()
    };
    for (arm, (pattern, body)) in ir.match_arms.iter().zip(arms.iter()) {
        assert_eq!(arm.body, Id(body.index()));
        assert_eq!(Some(arm.effect), a.pattern(pattern).unwrap().arm_effect);
    }
}

#[test]
fn public_constructors_and_opaque_payloads_stay_with_their_owners() {
    use crate::{
        analysis::{analyze_sources_with_graph, SourceAnalysis, SourceSelection},
        lookup::MODULE_LIMITS,
        source::{resolve_modules, Module, SourceTable},
    };
    let mut previous = None;
    for planning in [Planning::Guarded, Planning::Full] {
        let mut table = SourceTable::new(MODULE_LIMITS);
        let client = "type box { Wrap i32 }
            let main () = match Lib::Wrap (Lib::create 42) {
                case Lib::Wrap x -> let _ = Lib::read x in ()
            }";
        let library = "pub type opaque secret { Secret i32 }
            pub type box { Wrap secret }
            pub let create n = Secret n
            pub let read p = match p { case Secret n -> n }";
        let command = table.push(client).unwrap();
        let graph = resolve_modules(&mut table, &[command], |name, _| {
            Ok::<_, ()>(Some(Module::new(name, "Lib.glia", library).unwrap()))
        })
        .unwrap();
        let config = SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        };
        let a = analyze_sources_with_graph(&table, &graph, config, &mut (1 << 20)).unwrap();
        let ir = Program::build(&a, &mut 10000).unwrap();
        command::core_wat(&a, &mut 100000, PLAN, EMIT).unwrap();
        let [lib] = ir.modules.as_slice() else {
            panic!()
        };
        let secret = lib.algebraic.declarations[0]
            .constructor("Secret")
            .unwrap()
            .id;
        let wrap = lib.algebraic.declarations[1]
            .constructor("Wrap")
            .unwrap()
            .id;
        let local = ir.algebraic.declarations[0].constructor("Wrap").unwrap().id;
        assert_ne!(local, wrap);
        assert_ne!(previous, Some(wrap));
        previous = Some(wrap);
        assert_eq!(lib.algebraic.constructors.len(), 2);
        assert!(lib.algebraic.constructors.iter().all(|c| c.id == secret));
        assert_eq!(ir.algebraic.constructors.len(), 2);
        assert!(ir.algebraic.constructors.iter().all(|c| c.id == wrap));
        retry(&a);
    }
}

#[test]
fn nested_and_wide_tuples_use_separate_ordered_intervals() {
    for width in [3, 65, 1024] {
        let values = (0..width)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let source = format!("let main () = let _ = (true, ({values}), ()) in ()");
        let a = analyze(&source, Profile::Plain, Planning::Guarded);
        let mut work = u32::MAX;
        let ir = Program::build(&a, &mut work).unwrap();
        let fields = &ir.algebraic.fields;
        assert_eq!(fields.len(), width + 3);
        for (i, f) in fields[..width].iter().enumerate() {
            assert!(matches!(ir.node(f.expr).op,Op::Integer(n) if n==i as i32));
        }
        assert!(
            matches!(ir.node(fields[width+1].expr).op,Op::Tuple{start:0,len} if len as usize==width)
        );
        eprintln!(
            "width={width} work={} field_capacity={} field_bytes={}",
            u32::MAX - work,
            fields.capacity(),
            fields.capacity() * size_of::<TupleField>()
        );
    }
}

#[test]
fn unused_algebraic_helpers_do_not_mask_unsupported_forms() {
    for source in [
        "let unused () = (1,2,3) let main () = ()",
        "type t { X } let unused () = X let main () = ()",
        "let unused x = match x { case (a,b,c) -> a } let main () = ()",
        "let main () = let _ = ((1,2,3), None) in ()",
    ] {
        let a = analyze(source, Profile::Plain, Planning::Guarded);
        command::core_wat(&a, &mut 100000, PLAN, EMIT).unwrap();
    }
    let source = "let unused () = (1,2,3) let main () = let _ = {} in ()";
    let a = analyze(source, Profile::Plain, Planning::Guarded);
    let LowerFailure::Ir(Failure::Unsupported(site)) =
        command::core_wat(&a, &mut 100000, PLAN, EMIT).unwrap_err()
    else {
        panic!()
    };
    assert_eq!(&source[site.span], "{}");
}

#[test]
fn shared_polymorphic_forks_do_not_duplicate_calls() {
    let source = "type tree<'a> { Empty Leaf 'a Fork (tree<'a>, tree<'a>) }
        let t0 = Empty
        let t1 = Fork (t0,t0)
        let t2 = Fork (t1,t1)
        let main () = let _ = Fork (Leaf 1, t2) in ()";
    let a = analyze(source, Profile::Plain, Planning::Guarded);
    let ir = Program::build(&a, &mut 100000).unwrap();
    let plan = Plan::build(&ir, &mut 100000, PLAN).unwrap();
    let calls = plan
        .init
        .iter()
        .chain(plan.bodies.iter().flat_map(|b| &b.actions))
        .filter(|op| matches!(op, Action::Call { .. }))
        .count();
    assert!(calls <= 3, "{calls} calls");
}

#[test]
fn string_captures_count_both_wasm_parameters() {
    let a = analyze("let main () = ()", Profile::Plain, Planning::Guarded);
    let ir = Program::build(&a, &mut 100000).unwrap();
    let mut plan = Plan::build(&ir, &mut 100000, PLAN).unwrap();
    for index in 0..501 {
        plan.bodies[plan.entry].captures.push(specialize::Capture {
            binding: Symbol { owner: 0, index },
            kind: ValueKind::TEXT,
        });
    }
    assert_eq!(emit_unlimited(&plan, EMIT), Err(EmitFailure::LocalLimit));
}

#[test]
fn local_and_top_level_specializations_share_definition_order() {
    let source = "type tree<'a> { Empty Leaf 'a Fork (tree<'a>, tree<'a>) }
        let a = Empty
        let value = let b = Fork (a,a) in Fork (Leaf 1,b)
        let main () = let _ = value in ()";
    let a = analyze(source, Profile::Plain, Planning::Guarded);
    command::core_wat(&a, &mut 100000, PLAN, EMIT).unwrap();
}

#[test]
fn existing_closed_callback_can_still_use_polymorphic_none() {
    let source = "let none = None
        let visit n = match none { case Some x -> n+x case None -> n }
        let main () = let _ = List::map visit [1] in ()";
    let a = analyze(source, Profile::List, Planning::Guarded);
    command::core_wat(&a, &mut 100000, PLAN, EMIT).unwrap();
}

#[test]
fn existing_closed_fold_can_still_use_polymorphic_empty_list() {
    let source = "let empty = []
        let visit acc n = match empty { case [] -> acc+n case [x, ..xs] -> x+n }
        let main () = let _ = List::fold visit 0 [1] in ()";
    let a = analyze(source, Profile::List, Planning::Guarded);
    command::core_wat(&a, &mut 100000, PLAN, EMIT).unwrap();
}
