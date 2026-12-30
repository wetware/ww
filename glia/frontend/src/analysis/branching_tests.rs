use super::*;
use crate::{
    faults::TRIAL,
    ir, parse_phrase_with_status,
    types::{Join, JoinSource, RowExpr, Shape},
    Comparison, Phrase,
};

const OPS: &str = "operation Test::flag : unit -> bool !{input}
operation Test::read : unit -> i32 !{suspend}
operation Test::write : i32 -> i32 !{output, fail(WriteError)}";

// Learn Glia, frontier, 5d7d7157. Keep the path predicates and replace
// each list by its length until list construction is supported.
const LINKS: &str = include_str!("../../tests/fixtures/links.glia");

fn run(src: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_prelude_and_planning(
        src,
        17,
        Prelude {
            source: OPS,
            revision: 23,
            contracts: &[],
        },
        &mut (1 << 21),
        planner,
    )
}

fn join<'a>(a: &'a Analysis<'_>, operand: JoinOperand) -> &'a Join {
    let JoinSource::Join { index, .. } = operand.source() else {
        panic!()
    };
    let join = &a.graph().joins()[index as usize];
    assert_eq!(join.result, operand);
    join
}

#[test]
fn crawler_checks_each_condition_and_each_result_without_executing() {
    for planner in [Planning::Full, Planning::Guarded] {
        let a = run(LINKS, planner).unwrap();
        let (def, binding) = a.definitions().next().unwrap();
        let ty = a.graph().initializer(binding.id).unwrap().0.ty;
        let shape = |ty| a.graph().resolve(ty, &mut 1000).unwrap().1;
        let Shape::Arrow {
            argument, result, ..
        } = shape(ty)
        else {
            panic!()
        };
        assert_eq!(
            (shape(argument), shape(result)),
            (Shape::String, Shape::I32)
        );
        let mut expr = def.body;
        for (path, count) in [("/", 5), ("/about", 2), ("/docs", 1)] {
            let Expression::If(test, yes, no) = expr.kind() else {
                panic!()
            };
            assert_eq!(shape(a.fact(test).unwrap().judgment.ty), Shape::Bool);
            assert_eq!(shape(a.fact(expr).unwrap().judgment.ty), Shape::I32);
            let Expression::Compare(l, op, r) = test.kind() else {
                panic!()
            };
            assert_eq!(op.value, Comparison::Equal);
            assert_eq!(&LINKS[op.span], "==");
            assert!(matches!(r.kind(), Expression::String(s) if s == path));
            let usage = a.fact(l).unwrap().reference.unwrap();
            assert_eq!(
                Some(a.graph().instance(usage).unwrap().binding),
                a.parameters(binding.id).unwrap()[0].binding
            );
            assert!(matches!(yes.kind(), Expression::Integer(n) if n == count));
            expr = no;
        }
        assert!(matches!(expr.kind(), Expression::Integer(0)));
        assert!(ir::Program::build(&a, &mut 10000).is_ok());
    }
}

#[test]
fn precedence_non_associativity_and_incomplete_phrases() {
    for op in ["<", "<=", ">", ">=", "==", "!="] {
        let source = format!("if f 1 + 2 * 3 {op} -2147483648 then true else false");
        let p = parse_phrase_with_status(&source).unwrap();
        let Phrase::Expression(expr) = p.root() else {
            panic!()
        };
        let Expression::If(c, t, f) = expr.kind() else {
            panic!()
        };
        let Expression::Compare(l, cmp, r) = c.kind() else {
            panic!()
        };
        assert_eq!(&source[cmp.span], op);
        assert_eq!(cmp.value.spelling(), op);
        assert!(matches!(l.kind(), Expression::Infix(..)));
        assert!(matches!(r.kind(), Expression::Integer(i32::MIN)));
        assert!(matches!(t.kind(), Expression::Bool(true)));
        assert!(matches!(f.kind(), Expression::Bool(false)));
        run(
            &format!("let f x = x let main () = let _ = {source} in ()"),
            Planning::Guarded,
        )
        .unwrap();
    }
    for text in [
        "if",
        "if true",
        "if true then",
        "if true then ()",
        "if true then () else",
        "1 ==",
    ] {
        assert!(
            parse_phrase_with_status(text).err().unwrap().unexpected_eof,
            "{text}"
        );
    }
    for text in [
        "if then",
        "if true then else",
        "1 < 2 < 3",
        "a == b != c",
        "let if = 0",
    ] {
        assert!(
            !parse_phrase_with_status(text).err().unwrap().unexpected_eof,
            "{text}"
        );
    }
    assert!(parse_phrase_with_status("ifx Test::if").is_ok());
}

#[test]
fn inference_weak_sharing_and_diagnostic_spans() {
    for planner in [Planning::Guarded, Planning::Full] {
        for src in [
            r#"let is_root p = "/" == p let main () = if is_root "/" then () else ()"#,
            "let choose b a c = if b then a else c let main () = let _ = choose true 1 2 in choose false () ()",
            "let main () = if false then let x = true in () else ()",
            "let main () = if -2147483648 < 0 then () else ()",
            "let main () = if true then () else if false then () else ()",
            r#"let differs x = x != "é" let main () = if differs "é" then () else ()"#,
            "let f b = if b then b else false let main () = let _ = f true in ()",
        ] {
            run(src, planner).unwrap();
        }
        use Constructor::*;
        for (expr, site, expected, actual) in [
            ("if 1 then missing else ()", "1", Bool, Constructor::I32),
            ("if true then () else false", "false", Unit, Bool),
            (
                "if true then 1 else \"é\"",
                "\"é\"",
                Constructor::I32,
                String,
            ),
            (
                "if \"/\" == 1 then () else ()",
                "1",
                String,
                Constructor::I32,
            ),
            (
                "if \"/\" < missing then () else ()",
                "\"/\"",
                Constructor::I32,
                String,
            ),
            (
                "if true + 1 == 0 then () else ()",
                "true",
                Constructor::I32,
                Bool,
            ),
            (
                "let f = if true then (func x -> x) else (func x -> x) in let _ = f 1 in f ()",
                "()",
                Constructor::I32,
                Unit,
            ),
        ] {
            let src = format!("let main () = {expr}");
            let start = src.rfind(site).unwrap();
            assert_eq!(
                run(&src, planner).err(),
                Some(Failure::Mismatch {
                    site: Origin {
                        source: 17,
                        span: start..start + site.len()
                    },
                    expected,
                    actual
                }),
                "{src}"
            );
        }
        assert!(matches!(
            run("let main () = if true then let x = () in x else x", planner),
            Err(Failure::Unresolved(_))
        ));
    }
}

#[test]
fn condition_comparison_and_arms_keep_ordered_occurrences() {
    let source = "let choose () = if perform Test::flag () then perform Test::read () >= 0 else perform Test::write 4 == 0 let main () = ()";
    let foreign = parse_file(source).unwrap();
    for planner in [Planning::Full, Planning::Guarded] {
        let a = run(source, planner).unwrap();
        let body = a.definitions().next().unwrap().0.body;
        let Expression::If(c, t, f) = body.kind() else {
            panic!()
        };
        TRIAL.set(Some((0, 0)));
        assert!(a
            .effect(foreign.definitions().next().unwrap().body)
            .is_none());
        let outer = join(&a, a.effect(body).unwrap());
        let prefix = join(&a, outer.left);
        assert_eq!(
            (prefix.left, prefix.right, outer.right),
            (
                a.effect(c).unwrap(),
                a.effect(t).unwrap(),
                a.effect(f).unwrap()
            )
        );
        assert_eq!(prefix.origin.span, body.span().start..t.span().end);
        assert_eq!(outer.origin.span, body.span());
        for arm in [t, f] {
            let Expression::Compare(l, _, r) = arm.kind() else {
                panic!()
            };
            let j = join(&a, a.effect(arm).unwrap());
            assert_eq!(j.left, a.performed(l).unwrap().effect);
            assert_eq!(j.right, a.effect(r).unwrap());
        }
        assert_eq!(TRIAL.take().unwrap().0, 0);
        let mut rows = vec![outer.result.row()];
        let mut labels = Vec::new();
        while let Some(row) = rows.pop() {
            match a.graph().inspect(row, &mut 1000).unwrap() {
                RowExpr::Fixed(set, _) => labels.extend(set.map(|l| (l.name(), l.argument()))),
                RowExpr::Union(l, r, _) => rows.extend([r, l]),
                RowExpr::Unknown | RowExpr::Difference(..) => panic!(),
            }
        }
        assert_eq!(&labels[..2], &[("input", None), ("suspend", None)]);
        assert_eq!(labels.len(), 4);
        assert!(labels.contains(&("output", None)));
        assert!(labels.contains(&("fail", Some("WriteError"))));
    }
}

#[test]
fn purity_checks_even_literal_unselected_branches() {
    for planner in [Planning::Full, Planning::Guarded] {
        for (src, required) in [
            (
                "let main () !pure = if perform Test::flag () then () else ()",
                "perform Test::flag ()",
            ),
            (
                "let f () !pure = if false then perform Test::read () else 1 let main () = ()",
                "perform Test::read ()",
            ),
            (
                "let f () !pure = if true then 1 else perform Test::read () let main () = ()",
                "perform Test::read ()",
            ),
        ] {
            let Err(Failure::Conflict(c)) = run(src, planner) else {
                panic!()
            };
            assert_eq!(&src[c.required.span.clone()], required);
            assert_eq!(c.required.source, 17);
            assert_eq!(&src[c.pin().unwrap().origin.span.clone()], "!pure");
        }
    }
}

#[test]
fn equality_never_defaults_or_equates_function_effects() {
    for planner in [Planning::Guarded, Planning::Full] {
        run("let same x y = x == y let main () = ()", planner).unwrap();
        for src in [
            "let f () = 0 let main () = let _ = f == f in ()",
            "let f () = 0 let g () = perform Test::read () let main () = let _ = f == g in ()",
        ] {
            let at = src.find("==").unwrap();
            assert_eq!(
                run(src, planner).err(),
                Some(Failure::Unsupported(Origin {
                    source: 17,
                    span: at..at + 2
                }))
            );
        }
    }
}

#[test]
fn deeply_nested_conditionals_use_the_charged_task_stack() {
    let source = format!("let main () = {}()", "if true then () else ".repeat(2048));
    for planner in [Planning::Guarded, Planning::Full] {
        let mut work = 1 << 21;
        let a = analyze_with_planning(&source, 1, &mut work, planner).unwrap();
        assert_eq!(a.graph().joins().len(), 4096);
        let mut short = (1 << 21) - work - 1;
        assert_eq!(
            analyze_with_planning(&source, 1, &mut short, planner).err(),
            Some(Failure::Resource(Error::WorkLimit))
        );
        assert_eq!(short, 0);
    }
}

#[test]
fn returning_a_function_delays_its_effects_until_invocation() {
    let choose = "let read () = perform Test::read ()
                  let select flag !pure = if flag then read else read";
    for planner in [Planning::Guarded, Planning::Full] {
        let good = format!("{choose} let main () !pure = let _ = select true in ()");
        run(&good, planner).unwrap();
        let bad = format!("{choose} let main () !pure = let _ = select true () in ()");
        let Err(Failure::Conflict(c)) = run(&bad, planner) else {
            panic!()
        };
        assert_eq!(c.label.name(), "suspend");
        assert_eq!(&bad[c.required.span.clone()], "perform Test::read ()");
        assert_eq!(
            c.pin().unwrap().origin.span.start,
            bad.rfind("!pure").unwrap()
        );
    }
}

#[test]
fn repeated_calls_preserve_distinct_evidence_when_their_rows_are_equal() {
    let source = "let check f = if f () < f () then f () else f () let main () = ()";
    for planner in [Planning::Guarded, Planning::Full] {
        let a = run(source, planner).unwrap();
        let body = a.definitions().next().unwrap().0.body;
        let Expression::If(test, yes, no) = body.kind() else {
            panic!()
        };
        let Expression::Compare(left, _, right) = test.kind() else {
            panic!()
        };
        let calls = [left, right, yes, no].map(|expr| a.effect(expr).unwrap());
        for pair in calls.windows(2) {
            assert_eq!(pair[0].row(), pair[1].row());
            assert_ne!(pair[0].source(), pair[1].source());
        }
    }
}

#[test]
fn recursion_is_monomorphic_until_the_whole_group_is_checked() {
    for planning in [Planning::Full, Planning::Guarded] {
        let src = "let rec keep x n = if n == 0 then x else next x (n - 1)
                   and next y n = keep y n
                   let main () = if next true 1 then let _ = keep 7 2 + 1 in () else ()";
        let a = run(src, planning).unwrap();
        let ids: Vec<_> = a.definitions().map(|(_, b)| b.id).collect();
        assert_eq!(
            a.recursive_group(ids[1]).unwrap().collect::<Vec<_>>(),
            ids[..2]
        );
        assert!(a.recursive_group(ids[2]).is_none());
        for (src, kind) in [
            ("let f n = f n", "unresolved"),
            ("let rec f = 1", "value"),
            ("let rec f n = n and f x = x", "duplicate"),
            ("let rec f n = f (n, n)", "infinite"),
            ("let rec f n = if n == 0 then 1 else f true", "mismatch"),
            (
                "let rec f x = g x and g x = if f true then f 1 else false",
                "mismatch",
            ),
            ("let f x = x and g x = x", "parse"),
        ] {
            let input = format!("{src} let main () = ()");
            let err = run(&input, planning).err().unwrap();
            assert!(
                matches!(
                    (kind, &err),
                    ("unresolved", Failure::Unresolved(_))
                        | ("value", Failure::Unsupported(_))
                        | ("duplicate", Failure::DuplicateBinder(_))
                        | ("infinite", Failure::InfiniteType(_))
                        | ("mismatch", Failure::Mismatch { .. })
                        | ("parse", Failure::Parse { .. })
                ),
                "{src}: {err:?}"
            );
        }
    }
}

#[test]
fn recursive_rows_preserve_stage_and_callback_effects() {
    for planning in [Planning::Full, Planning::Guarded] {
        let visit = "let rec visit f n = if n == 0 then f n else step f (n - 1)
                     and step f n = visit f n
                     let emit n = perform Test::write n";
        for main in [
            "let main () !pure = let _ = visit emit in ()",
            "let main () !pure = let _ = step (func n -> n) 5 in ()",
            "let main () = let _ = visit emit 2 in ()",
        ] {
            run(&format!("{visit} {main}"), planning).unwrap();
        }
        let bad = format!("{visit} let main () !pure = let _ = step emit 1 in ()");
        assert!(matches!(run(&bad, planning), Err(Failure::Conflict(_))));
        let separate =
            "let rec spin n !pure = spin n and write n = perform Test::write n let main () = ()";
        run(separate, planning).unwrap();
        let linked = "let rec f n !pure = g n and g n = if n == 0 then perform Test::write n else f (n - 1) let main () = ()";
        assert!(matches!(run(linked, planning), Err(Failure::Conflict(_))));
    }
}

#[test]
fn recursive_rows_cannot_gain_labels_from_a_later_arrow_equality() {
    // E = E alone could satisfy the branch equality by inventing output.
    for body in ["spin x", "apply spin x", "apply (func y -> spin y) x"] {
        let src = format!(
            "let apply f x = f x
               let rec spin x = {body}
               let emit n = perform Test::write n
               let choose flag = if flag then spin else emit
               let main () = ()"
        );
        for planning in [Planning::Full, Planning::Guarded] {
            assert!(
                matches!(run(&src, planning), Err(Failure::Conflict(_))),
                "{body}"
            );
        }
    }
}

#[test]
fn monomorphic_edges_do_not_replay_the_enclosing_scheme() {
    let source = "let rec f n = if n == 0 then n else f (n - 1) let main () = let _ = f 1 in ()";
    let analysis = run(source, Planning::Guarded).unwrap();
    let (definition, binding) = analysis.definitions().next().unwrap();
    let Expression::If(_, _, call) = definition.body.kind() else {
        panic!()
    };
    let Expression::Apply(name, _) = call.kind() else {
        panic!()
    };
    let usage = analysis.fact(name).unwrap().reference.unwrap();
    let mut work = 4096;
    let mut view = analysis.graph().correspondence(usage, &mut work).unwrap();
    assert_eq!(view.declaration(), binding.id);
    assert_eq!(view.root(), None);
    view.visit(|_| panic!("fresh mapping inside group"))
        .unwrap();
    view.nested(|_, _| panic!("self-referential replay"))
        .unwrap();
    view.joins(|_, _, _| panic!("unreplayed join")).unwrap();
    assert!(!view.trace(0, |_| panic!("unreplayed equality")).unwrap());
}

#[test]
fn recursive_aliases_keep_independent_callback_effects() {
    for definition in [
        "let rec run f n = if n == 0 then f n else (if n == 1 then f else run f) (n - 1)",
        "let rec run f n = (if n == 1 then run f else f) n",
        "let run f n = let rec loop i = if i == 0 then f i else (if i == 1 then f else loop) (i - 1) in loop n",
        "let apply f x = f x
         let rec run f n = let touch x = f x in (if n == 0 then apply f else run f) n",
        "let apply f x = f x
         let rec run f n = let touch x = f x in (if n == 1 then run f else apply f) n",
    ] {
        let source = format!(
            "{definition}
            let emit n = perform Test::write n
            let main () = let _ = run emit 0 in ()"
        );
        for planning in [Planning::Full, Planning::Guarded] {
            run(&source, planning).unwrap();
            let pinned = source.replace("main () =", "main () !pure =");
            assert!(matches!(run(&pinned, planning), Err(Failure::Conflict(_))));
        }
    }
}
