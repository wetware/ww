//! Check the unmodified LALRPOP tables at test time. Re-audit on upgrades.
//! The pinned runtime shifts once per consumed token. A reduction that pops
//! k symbols changes stack length by 1-k. Every zero-pop reduction must
//! immediately shift the same lookahead or accept at EOF.
//! Thus T tokens (including any mode token) give at most 2T+1 symbols and
//! 2T+2 states. Expected-token simulation can add one state to its copy.

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = source.split_once(start).expect("missing LALRPOP section");
    assert!(!rest.contains(start), "unexpected {start}");
    rest.split_once(end)
        .expect("unterminated LALRPOP section")
        .0
}

fn table(source: &str, name: &str, state: &str) -> Vec<i16> {
    between(source, &format!("const __{name}: &[{state}] = &["), "];")
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(str::split_whitespace)
        .map(|n| n.strip_suffix(',').unwrap().parse().unwrap())
        .collect()
}

// LALRPOP enumerates the same productions for simulation and real reductions.
// Require consecutive rule indices and a final accept.
fn empty_reductions(source: &str) -> Vec<Option<usize>> {
    let rules = between(source, "match __reduce_index {", "_ => panic!");
    let mut entries = rules
        .split("\n            }")
        .map(str::trim)
        .collect::<Vec<_>>();
    let accept = entries.pop().unwrap();
    assert_eq!(
        accept,
        format!(
            "{} => __state_machine::SimulatedReduce::Accept,",
            entries.len()
        )
    );
    entries
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            assert!(rule.starts_with(&format!("{index} => {{")));
            let pop: usize = between(rule, "states_to_pop: ", ",").parse().unwrap();
            let nt = between(rule, "nonterminal_produced: ", ",")
                .parse()
                .unwrap();
            (pop == 0).then_some(nt)
        })
        .collect()
}

fn check(source: &str, state: &str, terminals_expected: usize) {
    assert!(source.starts_with("// auto-generated: \"lalrpop 0.23.2\""));
    assert_eq!(
        between(source, "fn uses_error_recovery(&self) -> bool {", "}").trim(),
        "false"
    );
    assert_eq!(between(source, "type StateIndex = ", ";"), state);
    let actions = table(source, "ACTION", state);
    let eof = table(source, "EOF_ACTION", state);
    let width: usize = between(source, "__ACTION[(state as usize) * ", " + integer]")
        .parse()
        .unwrap();
    let terminals = between(source, "const __TERMINAL: &[&str] = &[", "];");
    assert_eq!(terminals.trim().lines().count(), width);
    assert_eq!(width, terminals_expected);
    assert!(terminals.lines().all(|t| t.trim().len() <= 32));
    assert_eq!(actions.len(), width * eof.len());
    assert!(eof.iter().all(|&a| a <= 0));

    let empty = empty_reductions(source);
    // Negative actions encode reduction r as -(r+1).
    let accept = -(empty.len() as i32) - 1;
    let goto = between(source, "match nt {", "\n        }");
    for (row, end) in actions.chunks_exact(width).zip(&eof) {
        for (col, &action) in row.iter().chain([end]).enumerate() {
            let a = i32::from(action);
            assert!(a >= accept && a <= eof.len() as i32);
            if a >= 0 || a == accept {
                continue;
            }
            if let Some(nt) = empty[(-a - 1) as usize] {
                // Refuse a state-dependent goto until all paths are audited.
                let key = format!("\n            {nt} => ");
                let dest: usize = between(goto, &key, ",").parse().unwrap();
                if col == width {
                    assert_eq!(i32::from(eof[dest]), accept);
                } else {
                    assert!(
                        actions[dest * width + col] > 0,
                        "expected shift after {action}"
                    );
                }
            }
        }
    }
}

#[test]
fn empty_reductions_bound_stack_growth() {
    const {
        let tokens = glia_frontend::TOKEN_BUDGET + 1;
        assert!(2 * tokens + 2 <= 131_072);
        assert!(glia_frontend::SOURCE_BYTES <= 1_048_576);
    }
    check(
        include_str!(concat!(env!("OUT_DIR"), "/grammar.rs")),
        "i16",
        40,
    );
    check(
        include_str!(concat!(env!("OUT_DIR"), "/prelude.rs")),
        "i8",
        12,
    );
}
