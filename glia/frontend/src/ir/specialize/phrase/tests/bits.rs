use super::*;
use crate::{
    analysis::{session::Rejected, OrdinaryDeclaration, OrdinaryKind},
    lookup::MODULE_LIMITS,
    numeric::{
        ArithmeticError,
        BitOp::{self, *},
        Integer::{I32, U32},
    },
    source::SourceTable,
};

fn registry() -> (SourceTable, Vec<OrdinaryDeclaration>) {
    let mut table = SourceTable::new(MODULE_LIMITS);
    let declarations = [And, Or, Xor, Shl, Shr, Popcount].map(|op| {
        let name = format!("I32::{}", op.name());
        let span = 0..name.len();
        let source = table.push_auxiliary(name).unwrap();
        OrdinaryDeclaration {
            kind: OrdinaryKind::I32Bit(op),
            origin: Origin { source, span },
        }
    });
    (table, declarations.into())
}

pub(super) fn registered() -> Session<()> {
    let (table, declarations) = registry();
    Session::with_i32_bits(&table, &declarations, &mut 100000).unwrap()
}

#[test]
fn registry_is_explicit_bounded_and_validated() {
    let (table, mut entries) = registry();
    let create = |entries: &[OrdinaryDeclaration], mut work| {
        Session::<()>::with_i32_bits(&table, entries, &mut work)
    };
    assert!(create(&entries, 0).is_err());
    assert!(create(&[], 100000).is_err());
    assert!(create(&[entries[0].clone(), entries[0].clone()], 100000).is_err());
    entries[0].kind = OrdinaryKind::I32Bit(Or);
    assert!(create(&entries[..1], 100000).is_err());
    entries[0].kind = OrdinaryKind::U32Bit(And);
    assert!(create(&entries[..1], 100000).is_err());
    let mut session = Session::<()>::default();
    let parsed = parse_phrase("I32::popcount 1").unwrap();
    assert!(session
        .prepare(&parsed, 1, &mut 100000, |_, _| Ok::<_, ()>(()))
        .is_err());
}

fn evaluate(p: &Plan) -> i32 {
    let mut stack = vec![];
    for item in p.operations() {
        let ins = item.kind.numeric().unwrap();
        let pos = stack.len() - ins.arity();
        let NumericResult::Integer(result) = ins.eval(&stack[pos..]).unwrap() else {
            panic!()
        };
        stack.truncate(pos);
        stack.push(result);
    }
    let [I32(value)] = stack[..] else {
        panic!("expected a single i32 result")
    };
    value
}

#[test]
fn registered_bits_preserve_checked_operands_sites_and_effects() {
    let mut session = registered();
    for (n, (text, op, expected)) in [
        ("I32::shr 31 (-2147483648)", Shr, 1),
        ("I32::shr 0 (-1)", Shr, -1),
        ("I32::shr 1 (-1)", Shr, i32::MAX),
        ("I32::shr (-1) (-2147483648)", Shr, 1),
        ("I32::popcount 0", Popcount, 0),
        ("I32::shl 31 1", Shl, i32::MIN),
        ("I32::shr 32 (-1)", Shr, -1),
        ("I32::bit_and 3 6", And, 2),
        ("I32::bit_or 2 4", Or, 6),
        ("I32::bit_xor 3 6", Xor, 5),
        ("I32::popcount (-1)", Popcount, 32),
        ("I32::popcount (I32::shl 30 1)", Popcount, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let rev = n as u32 + 10;
        let p = submit(&mut session, rev, text);
        let item = p.operations().last().unwrap();
        assert_eq!(item.kind.numeric(), Some(NumericOp::I32Bit(op)));
        assert_eq!(item.result, p.judgment());
        assert_eq!(
            item.origin,
            Origin {
                source: rev,
                span: 0..text.len()
            }
        );
        assert_eq!(item.arithmetic, Some((p.effect(), 0..5 + op.name().len())));
        assert_eq!(evaluate(&p), expected);
    }
    let shr = NumericOp::I32Bit(BitOp::Shr);
    for args in [&[U32(31), I32(-1)][..], &[I32(1)], &[I32(1), U32(1)]] {
        assert_eq!(shr.eval(args), Err(ArithmeticError::InvalidOperands));
    }
}

#[test]
fn registered_bits_retain_session_bindings_and_charge_plan_work() {
    let mut session = registered();
    submit(&mut session, 10, "let h = -1");
    exact(&mut session, 11, "I32::popcount (I32::shr 1 h)");
    exact(&mut session, 12, "let high n = I32::shr 31 n");
    let parsed = parse_phrase("I32::shr 1 h").unwrap();
    let mut work = 100000;
    let prepared = session
        .prepare(&parsed, 13, &mut work, |v, w| {
            plan_algebraic(v, w, Limits::default())
        })
        .unwrap();
    let (p, _) = prepared.begin_evaluation();
    assert!(matches!(
        p.operations().last().unwrap().kind,
        Kind::I32Bit { op: Shr, .. }
    ));
}

#[test]
fn bare_and_partial_primitives_are_unsupported() {
    let mut session = registered();
    for (rev, text) in [(12, "I32::popcount"), (13, "I32::shl 1")] {
        let parsed = parse_phrase(text).unwrap();
        let mut work = 100000;
        let res = session.prepare(&parsed, rev, &mut work, |v, w| {
            plan(v, w, Limits::default())
        });
        assert!(matches!(
            res,
            Err(Rejected::Admission(Failure::Unsupported(_)))
        ));
    }
}

#[test]
fn champ_routes_high_bits_and_ranks_sparse_children() {
    // FNV-1a over the UTF-8 bytes of "+\0Â". The ordinary declarations
    // receive zero-extended bytes. The basis has its high bit set.
    let mut source = String::from("(-2128831035)");
    let mut hash = 0x811c_9dc5_u32;
    for byte in "+\0Â".bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(16_777_619);
        source = format!("((I32::bit_xor {source} {byte}) * 16777619)");
    }
    assert_eq!(hash as i32, -99_893_121);
    let mut session = registered();
    let mut revision = 10;
    let mut run = |text: &str| {
        revision += 1;
        evaluate(&submit(&mut session, revision, text))
    };
    assert_eq!(run(&source), hash as i32);

    // Children 3, 4 and 31. Subtracting one from the last branch wraps.
    let bitmap = 0x8000_0018_u32;
    for offset in (0..32).step_by(5) {
        let digit = (hash >> offset) & 31;
        let bit = 1_u32 << digit;
        let branch = format!("(I32::shl (I32::bit_and (I32::shr {offset} {source}) 31) 1)");
        assert_eq!(run(&branch), bit as i32);
        let occupied = format!("I32::bit_and (-2147483624) {branch}");
        let rank = format!("I32::popcount (I32::bit_and (-2147483624) ({branch} - 1))");
        assert_eq!(run(&occupied), (bitmap & bit) as i32);
        assert_eq!(run(&rank), (bitmap & (bit - 1)).count_ones() as i32);
    }
}
