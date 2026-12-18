//! Check a source revision once. Syntax and immutable facts live as long as
//! the result. Solver scratch and tentative refinements never escape.
use crate::types::{
    BindingId, Conflict, Constructor, Error, Graph, InstanceId, JoinOperand, Judgment, Origin,
    Planning, Row, SchemeStats,
};
use crate::{parse_file, DiagnosticKind, Expr, File, Span};

mod check;

/// Retain the parser diagnostic and the solver's owned conflict record.
/// Resource failures give no language verdict.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Parse {
        revision: u32,
        diagnostic: crate::Diagnostic,
    },
    Entry(Origin),
    Unresolved(Origin),
    NotCallable(Origin),
    Unsupported(Origin),
    Mismatch {
        site: Origin,
        expected: Constructor,
        actual: Constructor,
    },
    InfiniteType(Origin),
    Conflict(Conflict),
    Resource(Error),
    InvalidHandle,
}

impl Failure {
    pub fn is_resource(&self) -> bool {
        match self {
            Self::Parse { diagnostic, .. } => matches!(
                diagnostic.kind,
                DiagnosticKind::SourceLimit
                    | DiagnosticKind::TokenLimit
                    | DiagnosticKind::AllocationFailure
            ),
            Self::Resource(_) => true,
            _ => false,
        }
    }
}

enum Problem {
    Entry,
    Unresolved,
    NotCallable,
    Unsupported,
    Solver(Error),
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        Self::Solver(error)
    }
}

impl Problem {
    fn at(self, site: Origin) -> Failure {
        match self {
            Self::Entry => Failure::Entry(site),
            Self::Unresolved => Failure::Unresolved(site),
            Self::NotCallable => Failure::NotCallable(site),
            Self::Unsupported => Failure::Unsupported(site),
            Self::Solver(Error::Mismatch { expected, actual }) => Failure::Mismatch {
                site,
                expected,
                actual,
            },
            Self::Solver(Error::InfiniteType) => Failure::InfiniteType(site),
            Self::Solver(Error::Conflict(proof)) => Failure::Conflict(proof),
            Self::Solver(Error::InvalidHandle) => Failure::InvalidHandle,
            Self::Solver(error) => Failure::Resource(error),
        }
    }
}

/// Physical graph allocations during checking, including nested declarations.
/// Overlapping intervals must not be summed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub types: usize,
    pub rows: usize,
    pub equalities: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKind {
    Parameter,
    Function { parameter: Option<BindingId> },
    Value,
    Alias(BindingId),
}

#[derive(Debug)]
pub struct Binding {
    pub id: BindingId,
    /// Binder site, including the underscore for a discard.
    pub span: Span,
    /// The preceding visible binding. Discards never extend a scope.
    pub parent: Option<BindingId>,
    pub kind: BindingKind,
    pub allocation: Allocation,
    top_level: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Application {
    pub callee: Judgment,
    pub argument: Judgment,
    pub latent: Row,
}

#[derive(Clone, Copy, Debug)]
pub struct Fact {
    pub scope: Option<BindingId>,
    pub judgment: Judgment,
    /// Resolve a name occurrence through Graph::instance.
    pub reference: Option<InstanceId>,
    pub application: Option<Application>,
    /// Binding introduced by this local let, even when discarded.
    pub binding: Option<BindingId>,
    effect: JoinOperand,
}

pub struct Analysis<'s> {
    source: &'s str,
    revision: u32,
    file: File,
    graph: Graph,
    entry: BindingId,
    bindings: Vec<Binding>,
    facts: Vec<Option<Fact>>,
    stats: SchemeStats,
}

impl<'s> Analysis<'s> {
    pub fn source(&self) -> &'s str {
        self.source
    }
    pub fn revision(&self) -> u32 {
        self.revision
    }
    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn graph(&self) -> &Graph {
        &self.graph
    }
    pub fn entry(&self) -> BindingId {
        self.entry
    }
    pub fn stats(&self) -> SchemeStats {
        self.stats
    }
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// Source-order definitions paired with their exact binding identities.
    pub fn definitions(&self) -> impl Iterator<Item = (crate::Definition<'_>, &Binding)> {
        self.file
            .definitions()
            .zip(self.bindings.iter().filter(|b| b.top_level))
    }

    pub fn binding(&self, id: BindingId) -> Option<&Binding> {
        self.bindings.get(id.index as usize).filter(|b| b.id == id)
    }

    /// Reject expressions borrowed from another parse, even at identical spans.
    pub fn fact(&self, expr: Expr<'_>) -> Option<&Fact> {
        if !self.file.owns(expr) {
            return None;
        }
        self.facts[expr.index()].as_ref()
    }
}

/// Check a command using the default graph and planner. Parsing has its own
/// byte and token limits. The caller supplies one allowance for all inference.
pub fn analyze<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    run(source, revision, work, None)
}

/// Use the same source checker with an explicitly selected capture planner.
pub fn analyze_with_planning<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
    planning: Planning,
) -> Result<Analysis<'s>, Failure> {
    run(source, revision, work, Some(planning))
}

fn run<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
    planning: Option<Planning>,
) -> Result<Analysis<'s>, Failure> {
    let file = parse_file(source).map_err(|diagnostic| Failure::Parse {
        revision,
        diagnostic,
    })?;
    let mut graph = Graph::default();
    let mut span = 0..source.len();
    let checked = (|| {
        let mut tx = match planning {
            Some(policy) => graph.begin_with_planning(work, policy)?,
            None => graph.begin(work)?,
        };
        let result = check::command(&mut tx, &file, source, revision, &mut span)?;
        let stats = tx.scheme_stats();
        tx.commit()?;
        Ok((result, stats))
    })();
    let ((entry, bindings, facts), stats) = checked.map_err(|problem: Problem| {
        problem.at(Origin {
            source: revision,
            span,
        })
    })?;
    Ok(Analysis {
        source,
        revision,
        file,
        graph,
        entry,
        bindings,
        facts,
        stats,
    })
}
