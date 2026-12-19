//! Analysis-only counters. Resource failure publishes no graph or plan.
use glia_frontend::{
    analysis::{analyze_with_retention, Failure, Retention},
    types::{Error, Planning},
};
use std::fmt;

pub struct Sample {
    pub verdict: &'static str,
    work: u32,
    counts: Option<Counts>,
}

struct Counts {
    eligibility: u32,
    rows: usize,
    joins: usize,
    folded: usize,
    planning: u32,
    fallbacks: u32,
    replay: u32,
}

impl fmt::Display for Sample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "work={}", self.work)?;
        if let Some(c) = &self.counts {
            write!(
                f,
                ",eligibility={},rows={},joins={},folded={},planning={},fallbacks={},replay={}",
                c.eligibility, c.rows, c.joins, c.folded, c.planning, c.fallbacks, c.replay
            )?;
        }
        Ok(())
    }
}

pub fn run(src: &str, mode: u8) -> Sample {
    const WORK: u32 = 1 << 21;
    let mut work = WORK;
    let planning = if matches!(mode, b'M' | b'N') {
        Planning::Full
    } else {
        Planning::Guarded
    };
    let retention = if matches!(mode, b'M' | b'V') {
        Retention::Conservative
    } else {
        Retention::ClosedFirstOrder
    };
    let result = analyze_with_retention(src, 1, None, &mut work, planning, retention);
    let (verdict, counts) = match result {
        Ok(a) => {
            let stats = a.stats();
            let joins = a.graph().joins();
            (
                "ok",
                Some(Counts {
                    eligibility: a.retention_work(),
                    // Top-level intervals exclude the initial shared empty constant.
                    rows: 1 + a
                        .definitions()
                        .map(|(_, b)| b.allocation.rows)
                        .sum::<usize>(),
                    joins: joins.len(),
                    folded: joins.iter().filter(|j| j.identity.is_some()).count(),
                    planning: stats.planning,
                    fallbacks: stats.guard_fallbacks,
                    replay: stats.replay_work,
                }),
            )
        }
        Err(Failure::Resource(Error::RowLimit)) => ("RowLimit", None),
        Err(Failure::Resource(Error::WorkLimit)) => ("WorkLimit", None),
        Err(e) => panic!("unexpected failure {e:?}"),
    };
    Sample {
        verdict,
        counts,
        work: WORK - work,
    }
}
