use super::*;
use crate::ir::value::TypeId;
use std::rc::Rc;

struct Root(Rc<()>, u32);

struct Graph {
    left: Rc<()>,
    right: Rc<()>,
    different: bool,
    collide: bool,
    width: u32,
    fail: Option<u32>,
    fields: usize,
    split: bool,
    numeric: Option<[NumericValue; 2]>,
}

impl Default for Graph {
    fn default() -> Self {
        Self {
            left: Rc::new(()),
            right: Rc::new(()),
            different: false,
            collide: false,
            width: 2,
            fail: None,
            fields: 0,
            split: false,
            numeric: None,
        }
    }
}

impl Storage for Graph {
    type Root = Root;
    type Error = u32;

    fn same(&mut self, a: &Root, b: &Root) -> Result<bool, u32> {
        Ok(Rc::ptr_eq(&a.0, &b.0) && a.1 == b.1)
    }

    fn header(&mut self, root: &Root) -> Result<Header, u32> {
        let leaf = root.1 == 0 || (self.split && root.1 == 1);
        Ok(Header {
            descriptor: 42,
            constructor: Some(u32::from(!leaf)),
            fields: if leaf { 1 } else { self.width },
            hint: if self.collide { 0 } else { root.1 },
            cached_hash: Some(0),
        })
    }

    fn field(&mut self, root: &Root, index: u32) -> Result<Value<Root>, u32> {
        self.fields += 1;
        if self.fail == Some(index) && Rc::ptr_eq(&root.0, &self.right) {
            return Err(index);
        }
        if self.split && root.1 == 2 {
            // The first comparison of this left child succeeds. The second
            // has a different right endpoint despite identical bucket hints.
            let split = index == 1 && Rc::ptr_eq(&root.0, &self.right);
            return Ok(Value::Record(Root(root.0.clone(), u32::from(split))));
        }
        if self.split {
            return Ok(Value::Bits(root.1 as i32));
        }
        if root.1 == 0 {
            if let Some(values) = self.numeric {
                return Ok(Value::Numeric(
                    values[usize::from(Rc::ptr_eq(&root.0, &self.right))],
                ));
            }
            return Ok(Value::Bits(i32::from(
                self.different && Rc::ptr_eq(&root.0, &self.right),
            )));
        }
        // Two independent Fibonacci DAGs. All values share a cached hash.
        let depth = root.1.saturating_sub(1 + index % 2);
        Ok(Value::Record(Root(root.0.clone(), depth)))
    }
}

fn operation(comparison: Comparison) -> Kind {
    Kind::Equal {
        operand: TypeId(1),
        comparison,
    }
}

impl Graph {
    fn start(&self, depth: u32, limit: u32, comparison: Comparison) -> Equality<Root> {
        Equality::start(
            operation(comparison),
            Value::Record(Root(self.left.clone(), depth)),
            Value::Record(Root(self.right.clone(), depth)),
            limit,
        )
        .unwrap()
    }

    fn released(&self) {
        assert_eq!(Rc::strong_count(&self.left), 1);
        assert_eq!(Rc::strong_count(&self.right), 1);
    }

    fn run(&mut self, mut state: Equality<Root>, work: &mut u32) -> Result<bool, Failure<u32>> {
        loop {
            match state.step(self, work)? {
                ControlFlow::Continue(next) => state = next,
                ControlFlow::Break(value) => return Ok(value),
            }
        }
    }
}

#[test]
fn shared_graphs_and_exact_limits() {
    let mut g = Graph::default();
    let mut remaining = u32::MAX;
    let state = g.start(8192, 8193, Comparison::Equal);
    assert_eq!(g.run(state, &mut remaining), Ok(true));
    assert_eq!(g.fields, 8192 * 4 + 2);
    g.released();
    let cost = u32::MAX - remaining;
    eprintln!(
        "depth 8192, work {cost}, scratch {:?}",
        Equality::<Root>::scratch_bytes(8193)
    );
    let state = g.start(8192, 8193, Comparison::NotEqual);
    assert_eq!(g.run(state, &mut (cost - 1)), Err(Failure::Work));
    g.released();
    let state = g.start(8192, 8193, Comparison::NotEqual);
    assert_eq!(g.run(state, &mut { cost }), Ok(false));
    let state = g.start(8192, 8192, Comparison::NotEqual);
    assert_eq!(g.run(state, &mut { u32::MAX }), Err(Failure::Scratch));
    g.released();
}

#[test]
fn collisions_preserve_both_results_and_charge_probes() {
    let mut g = Graph::default();
    let mut ordinary = 100000;
    let state = g.start(96, 97, Comparison::Equal);
    assert_eq!(g.run(state, &mut ordinary), Ok(true));
    g.collide = true;
    let mut forced = 100000;
    let state = g.start(96, 97, Comparison::Equal);
    assert_eq!(g.run(state, &mut forced), Ok(true));
    assert!(forced < ordinary);
    g.different = true;
    let state = g.start(96, 97, Comparison::NotEqual);
    assert_eq!(g.run(state, &mut 100000), Ok(true));
    g.released();
}

#[test]
fn wide_projection_is_incremental_and_cancellation_drops_roots() {
    let mut g = Graph {
        width: 4096,
        ..Graph::default()
    };
    let mut state = g.start(1, 2, Comparison::Equal);
    for _ in 0..10 {
        let ControlFlow::Continue(next) = state.step(&mut g, &mut 100).unwrap() else {
            panic!()
        };
        state = next;
    }
    assert!(g.fields <= 20);
    drop(state);
    g.released();
    g.fail = Some(4095);
    let state = g.start(1, 2, Comparison::NotEqual);
    assert_eq!(g.run(state, &mut 100000), Err(Failure::Storage(4095)));
    g.released();
    g.fail = None;
    let state = g.start(1, 2, Comparison::Equal);
    assert_eq!(g.run(state, &mut 100000), Ok(true));
    g.released();
}

#[test]
fn identity_and_constructor_mismatch_need_no_table() {
    let mut g = Graph::default();
    for (right, expected) in [(1, true), (0, false)] {
        let state = Equality::start(
            operation(Comparison::Equal),
            Value::Record(Root(g.left.clone(), 1)),
            Value::Record(Root(g.left.clone(), right)),
            0,
        )
        .unwrap();
        assert_eq!(g.run(state, &mut 1), Ok(expected));
    }
    assert_eq!(g.fields, 0);
    g.released();
}

#[test]
fn the_same_left_node_can_have_different_right_partners() {
    let mut g = Graph {
        split: true,
        collide: true,
        ..Graph::default()
    };
    let state = g.start(2, 3, Comparison::Equal);
    assert_eq!(g.run(state, &mut 100), Ok(false));
    g.released();
}

#[test]
fn checked_phrase_operations_retain_the_comparison_after_source_release() {
    use crate::{
        analysis::session::Session,
        parse_phrase,
        phrase::{plan_algebraic, Limits},
    };
    for (expr, expected) in [("true != true", false), ("true == true", true)] {
        let op = {
            let parsed = parse_phrase(expr).unwrap();
            let mut session = Session::<()>::default();
            let mut work = 100000;
            let prepared = session
                .prepare(&parsed, 1, &mut work, |checked, work| {
                    plan_algebraic(checked, work, Limits::default()).map_err(|_| ())
                })
                .unwrap();
            let (plan, _) = prepared.begin_evaluation();
            plan.operations().last().unwrap().kind
        };
        let mut g = Graph::default();
        let state = Equality::start(op, Value::Bits(1), Value::Bits(1), 0).unwrap();
        assert_eq!(g.run(state, &mut 1), Ok(expected));
    }
}

#[test]
fn typed_numeric_leaves_compare_exactly_despite_hash_collisions() {
    use crate::numeric::{
        Float::{F32, F64},
        Integer::{I64, U64},
        NumericValue::{Float, Integer},
    };
    for (left, right, equal) in [
        (Float(F32(0x8000_0000)), Float(F32(0)), true),
        (Float(F64(1 << 63)), Float(F64(0)), true),
        (Float(F32(0x7f80_0001)), Float(F32(0xffc0_0002)), true),
        (
            Float(F64(0x7ff0_0000_0000_0001)),
            Float(F64(u64::MAX)),
            true,
        ),
        (Float(F64(1 << 32)), Float(F64(0)), false),
        (Float(F64(0)), Float(F32(0)), false),
        (Integer(I64(-1)), Integer(U64(u64::MAX)), false),
        (Integer(U64(1 << 63)), Integer(U64(0)), false),
        (Integer(U64(u64::MAX)), Integer(U64(u64::MAX)), true),
    ] {
        let mut g = Graph {
            numeric: Some([left, right]),
            collide: true,
            ..Graph::default()
        };
        let direct = || {
            Equality::start(
                operation(Comparison::Equal),
                Value::Numeric(left),
                Value::Numeric(right),
                0,
            )
            .unwrap()
        };
        assert_eq!(g.run(direct(), &mut 0), Err(Failure::Work));
        assert_eq!(g.run(direct(), &mut 1), Ok(equal));
        let state = g.start(8, 9, Comparison::NotEqual);
        assert_eq!(g.run(state, &mut 1000), Ok(!equal));
        g.released();
    }
}
