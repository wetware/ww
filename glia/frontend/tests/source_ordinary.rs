use glia_frontend::{
    analysis::{analyze_with_ordinary, Prelude, Retention},
    types::Planning,
};

#[path = "fixtures/ordinary_cases.rs"]
mod cases;
#[path = "fixtures/ordinary_checks.rs"]
mod checks;

#[test]
fn ordinary_matrix_and_m1() {
    assert_eq!(cases::matrix().count(), 72);
    assert_eq!(cases::m1().count(), 16);
    for c in cases::matrix().chain(cases::controls()).chain(cases::m1()) {
        let (items, n) = checks::inventory(c.profile);
        for (mode, planning, retention) in [
            ('K', Planning::Full, Retention::Conservative),
            ('L', Planning::Guarded, Retention::Conservative),
            ('X', Planning::Full, Retention::ClosedFirstOrder),
            ('Y', Planning::Guarded, Retention::ClosedFirstOrder),
        ] {
            let mut work = 1 << 21;
            let result = analyze_with_ordinary(
                c.source,
                1,
                Some(Prelude {
                    source: c.prelude,
                    revision: 9,
                    contracts: &[],
                }),
                &items[..n],
                &mut work,
                planning,
                retention,
            );
            let spent = (1 << 21) - work;
            let verdict = match &result {
                Ok(a) => {
                    checks::success(a, c.profile);
                    "checked"
                }
                Err(e) => checks::rejection(e),
            };
            println!(
                "ordinary-{}-{},{},{},{}",
                c.id, c.profile, mode, spent, verdict
            );
            assert_eq!(verdict, c.expected, "{} {:?}", c.id, result.err());
        }
    }
}

#[path = "../../frontend-cell/src/profile.rs"]
mod profile;

#[test]
fn unselected_name_and_checked_external_alias_stop_at_different_stages() {
    use glia_frontend::{
        command::core_wat,
        diagnostic::{Class, Stage},
        types::Origin,
    };

    let src = "let unused = (Byte::of_i32) let main () = ()";
    let (items, n) = checks::inventory("All");
    for planner in [Planning::Full, Planning::Guarded] {
        let mut work = profile::WORK;
        let failure = glia_frontend::analysis::analyze_with_planning(src, 19, &mut work, planner)
            .err()
            .unwrap();
        let check = failure.observation();
        assert_eq!(
            (check.stage, check.class),
            (Stage::Check, Class::Unsupported)
        );
        assert_eq!(
            check.primary,
            Some(Origin {
                source: 19,
                span: 14..26
            })
        );

        let mut work = profile::WORK;
        let analysis = analyze_with_ordinary(
            src,
            19,
            None,
            &items[..n],
            &mut work,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let failure = core_wat(&analysis, &mut work, profile::PLAN, profile::EMIT).unwrap_err();
        drop(analysis);
        let lowering = failure.observation();
        assert_eq!(
            (lowering.stage, lowering.class),
            (Stage::Ir, Class::Unsupported)
        );
        assert_eq!(
            lowering.primary,
            Some(Origin {
                source: 19,
                span: 13..27
            })
        );
    }
}

#[test]
fn i32_bits_preserve_checked_identity_and_argument_order() {
    use glia_frontend::{
        analysis::{
            analyze_sources, BindingKind, Failure, OrdinaryDeclaration, OrdinaryKind,
            SourceAnalysis, SourceSelection,
        },
        numeric::BitOp,
        source::{SourceLimits, SourceTable},
        types::{Origin, Shape},
    };
    let src = "let shift = I32::shr
        let mask = I32::shl 31 1
        let top = shift 31 mask
        let main () !pure =
          let bits = I32::bit_or (I32::bit_and mask top) (I32::bit_xor mask top) in
          let _ = I32::popcount bits in ()";
    let names = "I32::bit_and\nI32::bit_or\nI32::bit_xor\nI32::shl\nI32::shr\nI32::popcount";
    let mut sources = SourceTable::new(SourceLimits::new(4, 4096, 8192));
    let command = sources.push_command(src).unwrap();
    let source = sources.push_auxiliary(names).unwrap();
    let mut declarations = [
        BitOp::And,
        BitOp::Or,
        BitOp::Xor,
        BitOp::Shl,
        BitOp::Shr,
        BitOp::Popcount,
    ]
    .map(|op| {
        let name = format!("I32::{}", op.name());
        let start = names.find(&name).unwrap();
        OrdinaryDeclaration {
            kind: OrdinaryKind::I32Bit(op),
            origin: Origin {
                source,
                span: start..start + name.len(),
            },
        }
    });
    for planning in [Planning::Full, Planning::Guarded] {
        let check = |items: &[OrdinaryDeclaration]| {
            analyze_sources(
                &sources,
                SourceAnalysis {
                    command,
                    prelude: None,
                    revision: 1,
                    planning,
                    retention: Retention::Conservative,
                    selection: SourceSelection::Ordinary(items),
                },
                &mut (1 << 20),
            )
            .map_err(Box::new)
        };
        assert!(matches!(
            *check(&[]).err().unwrap(),
            Failure::Unsupported(_)
        ));
        let a = check(&declarations).unwrap();
        let shift = a
            .bindings()
            .iter()
            .find(|b| &src[b.span.clone()] == "shift")
            .unwrap();
        let BindingKind::Alias(target) = shift.kind else {
            panic!("missing primitive alias")
        };
        assert_eq!(
            a.ordinary(target).unwrap().kind,
            OrdinaryKind::I32Bit(BitOp::Shr)
        );
        let call = a
            .definitions()
            .map(|(def, _)| def.body)
            .find(|e| &src[e.span()] == "shift 31 mask")
            .unwrap();
        let stages: Vec<_> = a.stages(call).unwrap().collect();
        assert_eq!(stages.len(), 2);
        assert_eq!(&src[stages[0].0.span()], "31");
        assert_eq!(&src[stages[1].0.span()], "mask");
        assert_eq!(stages[1].1.span, call.span());
        assert_eq!(
            a.graph()
                .resolve(stages[1].1.result.ty, &mut (1 << 20))
                .unwrap()
                .1,
            Shape::I32
        );
        declarations[0].kind = OrdinaryKind::I32Bit(BitOp::Or);
        assert!(matches!(
            *check(&declarations[..1]).err().unwrap(),
            Failure::InvalidHandle
        ));
        declarations[0].kind = OrdinaryKind::I32Bit(BitOp::And);
    }
}

#[test]
fn i32_from_u8_preserves_checked_identity_and_source_origin() {
    use glia_frontend::{
        analysis::{
            analyze_sources, BindingKind, Failure, IntegerFunction, OrdinaryDeclaration,
            OrdinaryKind, SourceAnalysis, SourceSelection,
        },
        diagnostic::{Class, Stage},
        numeric::IntegerKind::{I32, U8},
        source::{SourceLimits, SourceTable},
        types::{Origin, Shape},
    };
    let src = "let widen = I32::from_u8
        let widened = widen 255
        let main () !pure = let _ = widened in ()";
    let names = "I32::from_u8\nI32::from_i32";
    let mut sources = SourceTable::new(SourceLimits::new(4, 4096, 8192));
    let command = sources.push_command(src).unwrap();
    let source = sources.push_auxiliary(names).unwrap();
    let start = names.find("I32::from_u8").unwrap();
    let good = OrdinaryDeclaration {
        kind: OrdinaryKind::Integer(I32, IntegerFunction::From(U8)),
        origin: Origin {
            source,
            span: start..start + "I32::from_u8".len(),
        },
    };
    let wrong_start = names.find("I32::from_i32").unwrap();
    let wrong = OrdinaryDeclaration {
        kind: good.kind,
        origin: Origin {
            source,
            span: wrong_start..wrong_start + "I32::from_i32".len(),
        },
    };
    for planning in [Planning::Full, Planning::Guarded] {
        let check = |items: &[OrdinaryDeclaration]| {
            analyze_sources(
                &sources,
                SourceAnalysis {
                    command,
                    prelude: None,
                    revision: 1,
                    planning,
                    retention: Retention::Conservative,
                    selection: SourceSelection::Ordinary(items),
                },
                &mut (1 << 20),
            )
            .map_err(Box::new)
        };
        assert!(matches!(
            *check(&[]).err().unwrap(),
            Failure::Unsupported(_)
        ));
        assert!(matches!(
            *check(std::slice::from_ref(&wrong)).err().unwrap(),
            Failure::InvalidHandle
        ));
        let a = check(std::slice::from_ref(&good)).unwrap();
        let widen = a
            .bindings()
            .iter()
            .find(|b| &src[b.span.clone()] == "widen")
            .unwrap();
        let BindingKind::Alias(target) = widen.kind else {
            panic!("missing conversion alias")
        };
        assert_eq!(a.ordinary(target).unwrap().kind, good.kind);
        let call = a
            .definitions()
            .map(|(def, _)| def.body)
            .find(|e| &src[e.span()] == "widen 255")
            .unwrap();
        let stages: Vec<_> = a.stages(call).unwrap().collect();
        assert_eq!(stages.len(), 1);
        assert_eq!(&src[stages[0].0.span()], "255");
        assert_eq!(
            a.graph()
                .resolve(stages[0].1.argument.ty, &mut (1 << 20))
                .unwrap()
                .1,
            Shape::Integer(U8)
        );
        assert_eq!(
            a.graph()
                .resolve(stages[0].1.result.ty, &mut (1 << 20))
                .unwrap()
                .1,
            Shape::Integer(I32)
        );
        let mut work = profile::WORK;
        let failure = glia_frontend::command::core_wat(&a, &mut work, profile::PLAN, profile::EMIT)
            .unwrap_err();
        let lowering = failure.observation();
        assert_eq!(
            (lowering.stage, lowering.class),
            (Stage::Specialization, Class::Unsupported)
        );
    }
}
