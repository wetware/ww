//! Shared graph counters for the native and ordinary Cell probes.
use super::families::{self, Family};
use glia_frontend::types::{Error, Graph, SchemeStats};
use std::fmt;

pub fn graph(mode: u8) -> Graph {
    match mode {
        b'A' | b'C' => Graph::reference(),
        b'B' | b'D' => Graph::factoring(),
        b'E' => Graph::summarizing(),
        b'H' => Graph::default(),
        b'I' => Graph::endpoints(),
        _ => panic!("unknown graph policy"),
    }
}

pub struct Sample {
    pub depth: usize,
    pub rows: usize,
    pub equations: usize,
    pub stats: SchemeStats,
    pub work: u32,
    pub verdict: Result<(), Error>,
}

impl Sample {
    pub fn run(graph: &mut Graph, family: Family, mode: u8) -> Self {
        let mut work = family.budget();
        let mut depth = 0;
        let mut tx = graph.begin(&mut work).unwrap();
        let build = families::run(&mut tx, family, &mut depth, mode >= b'C');
        // Sample partial physical storage before a failed transaction rolls back.
        let stats = tx.scheme_stats();
        let rows = tx.row_count();
        let equations = tx.constraints().len();
        let verdict = tx.commit();
        assert_eq!(build, verdict);
        if verdict.is_err() {
            assert!(graph.constraints().is_empty());
            assert!(graph.joins().is_empty());
        }
        Self {
            depth,
            rows,
            equations,
            stats,
            work: family.budget() - work,
            verdict,
        }
    }

    pub fn outcome(&self) -> &'static str {
        match self.verdict {
            Ok(()) => "ok",
            Err(Error::RowLimit) => "RowLimit",
            Err(Error::WorkLimit) => "WorkLimit",
            Err(Error::EqualityLimit) => "EqualityLimit",
            ref other => panic!("unexpected graph outcome {other:?}"),
        }
    }
}

// Print after sampling the allocator. The replay script checks every counter.
impl fmt::Display for Sample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.stats;
        write!(
            f,
            concat!(
                "work={},depth={},rows={},eq={},uses={},unknowns={},omitted_unknowns={},",
                "physical_unions={},empty_left={},empty_right={},identical={},",
                "planning={},classification={},scratch={},replay_work={},removed_rows={},removed_equalities={},",
                "summaries={},summary_interface={},summary_work={},summary_replay={},summary_fallbacks={},",
                "prefix_attempts={},prefix_fallbacks={},prefix_plans={},prefix_work={},",
                "prefix_declined_work={},prefix_bytes={},",
                "endpoint_attempts={},endpoint_fallbacks={},endpoint_plans={},endpoint_work={},",
                "endpoint_declined_work={},endpoint_bytes={},endpoint_replay={}"
            ),
            self.work,
            self.depth,
            self.rows,
            self.equations,
            s.uses,
            s.unknowns,
            s.omitted_unknowns,
            s.physical_unions,
            s.empty_left,
            s.empty_right,
            s.identical,
            s.planning,
            s.classification,
            s.scratch,
            s.replay_work,
            s.removed_rows,
            s.removed_equalities,
            s.summaries,
            s.summary_interface,
            s.summary_work,
            s.summary_replay,
            s.summary_fallbacks,
            s.prefix_attempts,
            s.prefix_fallbacks,
            s.prefix_plans,
            s.prefix_work,
            s.prefix_declined_work,
            s.prefix_bytes,
            s.endpoint_attempts,
            s.endpoint_fallbacks,
            s.endpoint_plans,
            s.endpoint_work,
            s.endpoint_declined_work,
            s.endpoint_bytes,
            s.endpoint_replay,
        )
    }
}
