//! Finite first-command types. A transaction refines a shared graph.
//! Commit checks all pending effects before publishing either kind of refinement.
#[cfg(test)]
mod application_tests;
mod declarations;
#[cfg(test)]
mod discharge_tests;
mod effects;
#[cfg(test)]
mod preparation_tests;
mod schemes;
use crate::numeric::IntegerKind;
pub use declarations::{
    ConstructorDeclaration, ConstructorId, DeclarationId, EqualitySummary, TypeDeclaration,
    TypeParameter, TypeTemplate, TypeTemplateKind, TypeVisibility,
};
pub(crate) use effects::charge;
use effects::EffectRow;
pub use effects::{
    AbortId, Conflict, ExitId, FailureId, Label, Labels, Origin, Pin, Reason, RowExpr, Step,
    MAX_EQUALITIES, MAX_EVIDENCE, MAX_LABELS, MAX_LABEL_BYTES, MAX_ROWS,
};
pub(crate) use schemes::SchemeTraversal;
pub use schemes::{
    BindingId, Correspondence, Declaration, Derivation, Endpoint, EndpointOperand, Identity,
    Initializer, Instance, InstanceId, Join, JoinOperand, JoinSource, Mapping, Obligation,
    ReplayEvidence, SchemeStats, Slot,
};
use std::sync::atomic::{AtomicU32, Ordering};

/// Implementation budget for the graph, independent of source nesting.
pub const MAX_NODES: usize = 1 << 17;

/// Stable across commits. Equality compares handles, not resolved types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ty {
    index: u32,
    birth: u32,
}

/// Identity in the checker's row table. No identity denotes purity by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Row {
    index: u32,
    birth: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judgment {
    pub ty: Ty,
    pub evaluation: Row,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Variable,
    Unit,
    Integer(IntegerKind),
    Bool,
    String,
    Bytes,
    Option(Ty),
    /// Immutable resident map from keys to values.
    Map(Ty, Ty),
    List(Ty),
    /// Ordered components. Reusing the same handle expresses sharing.
    Pair(Ty, Ty),
    /// Tuple of three or more components. Arity is the length of the argument
    /// set, so `(a, b, c)` is distinct from `(a, (b, c))`.
    Tuple(ArgumentSetId),
    /// Nominal application identified by declaration identity, not spelling.
    Nominal {
        declaration: DeclarationId,
        arguments: ArgumentSetId,
    },
    Arrow {
        argument: Ty,
        latent: Row,
        result: Ty,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ArgumentSetId {
    index: u32,
    birth: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constructor {
    Unit,
    Integer(IntegerKind),
    Bool,
    String,
    Bytes,
    Option,
    Map,
    List,
    Pair,
    Tuple,
    Nominal(DeclarationId),
    Function,
}

impl Constructor {
    /// Signed 32-bit integer constructor.
    pub const I32: Self = Self::Integer(IntegerKind::I32);

    /// Compatibility spelling for the unsigned eight-bit integer.
    #[allow(non_upper_case_globals)]
    pub const Byte: Self = Self::Integer(IntegerKind::U8);
}

impl Shape {
    /// Signed 32-bit integer shape.
    pub const I32: Self = Self::Integer(IntegerKind::I32);

    /// Compatibility spelling for the unsigned eight-bit integer.
    #[allow(non_upper_case_globals)]
    pub const Byte: Self = Self::Integer(IntegerKind::U8);

    fn with_arguments(self, arguments: ArgumentSetId) -> Result<Self, Error> {
        match self {
            Self::Tuple(_) => Ok(Self::Tuple(arguments)),
            Self::Nominal { declaration, .. } => Ok(Self::Nominal {
                declaration,
                arguments,
            }),
            _ => Err(Error::InvalidHandle),
        }
    }

    pub(crate) fn constructor(self) -> Constructor {
        match self {
            Self::Variable => unreachable!("variable handled before decomposition"),
            Self::Unit => Constructor::Unit,
            Self::Integer(kind) => Constructor::Integer(kind),
            Self::Bool => Constructor::Bool,
            Self::String => Constructor::String,
            Self::Bytes => Constructor::Bytes,
            Self::Option(_) => Constructor::Option,
            Self::Map(..) => Constructor::Map,
            Self::List(_) => Constructor::List,
            Self::Pair(..) => Constructor::Pair,
            Self::Tuple(_) => Constructor::Tuple,
            Self::Nominal { declaration, .. } => Constructor::Nominal(declaration),
            Self::Arrow { .. } => Constructor::Function,
        }
    }
}

/// Attach the checker's source span at the call site. Errors never own a graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Conflict(Conflict),
    RowLimit,
    EqualityLimit,
    LabelLimit,
    LabelSizeLimit,
    Mismatch {
        expected: Constructor,
        actual: Constructor,
    },
    InfiniteType,
    NodeLimit,
    SchemeLimit,
    WorkLimit,
    Allocation,
    IdentityLimit,
    InvalidHandle,
}

/// Retained exact equality. Provenance does not affect solving.
#[derive(Debug, PartialEq, Eq)]
pub struct RowEquality {
    pub left: Row,
    pub right: Row,
    pub origin: Origin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Requirement {
    None,
    Equality,
    Key,
}

#[derive(Clone, Copy)]
struct Node {
    parent: Ty,
    rank: u8,
    shape: Shape,
    birth: u32,
    // Structural equality and map-key obligations attach to a type variable class.
    requirement: Requirement,
    integer_only: bool,
    // Traversal scratch only. Even values mark active nodes, odd finished.
    visit: u64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ReplayPolicy {
    Full,
    Factoring,
    Projection,
    Covering,
    #[default]
    Endpoints,
}

/// Capture discovery is independent of the graph's replay policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Planning {
    /// Resolve every older type after checking each function.
    Full,
    /// Use declaration-local scratch when the mutation trail proves closure.
    Guarded,
}

/// A graph keeps one replay policy for its lifetime. The default factors
/// independent components, projects eligible connected witnesses and
/// tries ordered covering prefixes, then certified pinned endpoints.
#[derive(Default)]
pub struct Graph {
    replay: ReplayPolicy,
    nodes: Vec<Node>,
    arguments: Vec<Ty>,
    argument_sets: Vec<(u32, std::ops::Range<u32>)>,
    constraints: Vec<RowEquality>,
    pins: Vec<u64>,
    rows: Vec<EffectRow>,
    labels: Vec<Label>,
    epoch: u64,
    schemes: schemes::Store,
}

impl Graph {
    /// Full ordered replay. Use Transaction::union for unsimplified construction.
    pub fn reference() -> Self {
        Self {
            replay: ReplayPolicy::Full,
            ..Self::default()
        }
    }

    /// Factor independent private components without connected projection.
    pub fn factoring() -> Self {
        Self {
            replay: ReplayPolicy::Factoring,
            ..Self::default()
        }
    }

    /// Factor and project without trying ordered covering prefixes.
    pub fn summarizing() -> Self {
        Self {
            replay: ReplayPolicy::Projection,
            ..Self::default()
        }
    }

    /// Stop after ordered covering prefixes, without trying pinned endpoints.
    pub fn covering() -> Self {
        Self {
            replay: ReplayPolicy::Covering,
            ..Self::default()
        }
    }

    /// Explicitly select the default policy, including certified pinned endpoints.
    pub fn endpoints() -> Self {
        Self {
            replay: ReplayPolicy::Endpoints,
            ..Self::default()
        }
    }

    pub(crate) fn shape_root_steps(&self, ty: Ty) -> Result<(Ty, Shape, usize), Error> {
        let mut id = ty;
        for step in 1..=self.nodes.len() + 1 {
            let node = self.node(id)?;
            if node.parent == id {
                return Ok((id, node.shape, step));
            }
            id = node.parent;
        }
        Err(Error::InvalidHandle)
    }

    pub(crate) fn type_table_len(&self) -> usize {
        self.nodes.len()
    }

    fn node(&self, id: Ty) -> Result<Node, Error> {
        self.nodes
            .get(id.index as usize)
            .copied()
            .filter(|node| node.birth == id.birth)
            .ok_or(Error::InvalidHandle)
    }

    // Rank bounds the path without path compression. Guarded planning
    // relies on solve logging every change to an existing parent or shape.
    // See doc/glia/schemes.md#guarded-planning.
    fn find(&self, mut id: Ty, work: &mut u32) -> Result<(Ty, Node), Error> {
        loop {
            effects::charge(work, 1)?;
            let node = self.node(id)?;
            if node.parent == id {
                return Ok((id, node));
            }
            id = node.parent;
        }
    }

    /// Inspect a type through a committed or prepared graph.
    pub fn resolve(&self, ty: Ty, work: &mut u32) -> Result<(Ty, Shape), Error> {
        self.find(ty, work).map(|(root, node)| (root, node.shape))
    }

    /// True only for a proved fixed-empty row. Used when indexing static
    /// callback effect sites so pure construction joins are omitted.
    pub(crate) fn row_is_empty(&self, id: Row) -> bool {
        self.row(id)
            .ok()
            .is_some_and(|row| row.constant() == Some(0))
    }

    /// Read-only shape lookup for checker observations. Makes no allocation and
    /// charges no work. Corrupt or stale handles return None.
    pub(crate) fn shape(&self, ty: Ty) -> Option<Shape> {
        let mut id = ty;
        for _ in 0..=self.nodes.len() {
            let node = self.node(id).ok()?;
            if node.parent == id {
                return Some(node.shape);
            }
            id = node.parent;
        }
        None
    }

    pub fn constraints(&self) -> &[RowEquality] {
        &self.constraints
    }

    /// Arguments of a tuple or nominal application by argument-set identity.
    pub fn arguments(&self, id: ArgumentSetId) -> Option<&[Ty]> {
        let (birth, range) = self.argument_sets.get(id.index as usize)?;
        if *birth != id.birth {
            return None;
        }
        self.arguments.get(range.start as usize..range.end as usize)
    }

    fn args(&self, id: ArgumentSetId) -> Result<&[Ty], Error> {
        self.arguments(id).ok_or(Error::InvalidHandle)
    }

    /// Use guarded planning with one cumulative work allowance for the batch.
    /// Dropping the transaction without committing restores the graph.
    pub fn begin<'a>(&'a mut self, work: &'a mut u32) -> Result<Transaction<'a>, Error> {
        self.begin_with_planning(work, Planning::Guarded)
    }

    /// Select capture discovery for this batch, including nested declarations.
    pub fn begin_with_planning<'a>(
        &'a mut self,
        work: &'a mut u32,
        planning: Planning,
    ) -> Result<Transaction<'a>, Error> {
        // Never recycle a handle from a failed transaction, even if its slot
        // is reused. One stamp per batch, shared across graph instances.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let birth = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::IdentityLimit)?;
        Ok(Transaction {
            birth,
            work,
            start: self.nodes.len(),
            start_arguments: self.arguments.len(),
            start_argument_sets: self.argument_sets.len(),
            pending: Vec::new(),
            equalities: self.constraints.len(),
            rows: self.rows.len(),
            labels: self.labels.len(),
            schemes: self.schemes.mark(),
            planning,
            stats: SchemeStats::default(),
            depth: 0,
            graph: self,
            trail: Vec::new(),
            equations: Vec::new(),
            visits: Vec::new(),
            failure: None,
        })
    }
}

struct Undo {
    child: Ty,
    root: Ty,
    rank: u8,
    shape: Shape,
    requirement: Requirement,
    integer_only: bool,
}

pub struct Transaction<'a> {
    graph: &'a mut Graph,
    start: usize,
    start_arguments: usize,
    start_argument_sets: usize,
    pending: Vec<(Ty, Requirement)>,
    equalities: usize,
    rows: usize,
    labels: usize,
    birth: u32,
    work: &'a mut u32,
    failure: Option<Error>,
    schemes: schemes::Mark,
    planning: Planning,
    stats: SchemeStats,
    depth: usize,
    trail: Vec<Undo>,
    equations: Vec<(Ty, Ty)>,
    visits: Vec<(Ty, bool)>,
}

/// Keeps the graph exclusively borrowed and rollback armed until start.
/// Admission output cannot borrow the tentative graph or its work counter.
#[must_use = "dropping preparation rolls back the transaction"]
pub(crate) struct Prepared<'a, T> {
    tx: Transaction<'a>,
    admitted: T,
}

impl<T> Prepared<'_, T> {
    /// Call after the final cancellation check and all fallible reservations.
    /// A later evaluation failure cannot undo shared refinements. Publishing
    /// a name with its value is a separate step after successful evaluation.
    pub(crate) fn begin_evaluation(mut self) -> T {
        let tx = &mut self.tx;
        tx.trail.clear();
        tx.start = tx.graph.nodes.len();
        tx.start_arguments = tx.graph.arguments.len();
        tx.start_argument_sets = tx.graph.argument_sets.len();
        tx.equalities = tx.graph.constraints.len();
        tx.rows = tx.graph.rows.len();
        tx.labels = tx.graph.labels.len();
        tx.schemes = tx.graph.schemes.mark();
        self.admitted
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        for undo in self.trail.drain(..).rev() {
            self.graph.nodes[undo.child.index as usize].parent = undo.child;
            let root = &mut self.graph.nodes[undo.root.index as usize];
            root.rank = undo.rank;
            root.shape = undo.shape;
            root.requirement = undo.requirement;
            root.integer_only = undo.integer_only;
        }
        self.graph.nodes.truncate(self.start);
        self.graph.arguments.truncate(self.start_arguments);
        self.graph.argument_sets.truncate(self.start_argument_sets);
        self.graph.constraints.truncate(self.equalities);
        self.graph.pins.truncate(self.equalities.div_ceil(64));
        self.graph.rows.truncate(self.rows);
        self.graph.labels.truncate(self.labels);
        self.graph.schemes.restore(self.schemes);
    }
}

pub(crate) fn push<T>(v: &mut Vec<T>, item: T) -> Result<(), Error> {
    v.try_reserve(1).map_err(|_| Error::Allocation)?;
    v.push(item);
    Ok(())
}

impl<'a> Transaction<'a> {
    /// Stamp declaration identities created by the source checker.
    pub(crate) fn birth(&self) -> u32 {
        self.birth
    }

    pub fn remaining(&self) -> u32 {
        *self.work
    }

    pub fn constraints(&self) -> &[RowEquality] {
        &self.graph.constraints[self.equalities..]
    }

    /// Read-only graph access for post-check index construction. Callers must
    /// not retain this borrow across a mutable transaction operation.
    pub(crate) fn graph(&self) -> &Graph {
        self.graph
    }

    /// Check the same obligations as commit, then discard the refinements.
    pub fn probe(self) -> Result<(), Error> {
        self.prepare(|_, _| Ok(())).map(drop)
    }

    /// Validate once before bounded, read-only admission. An error from
    /// either phase drops the transaction without refunding spent work.
    pub(crate) fn prepare<T, E: From<Error>>(
        mut self,
        admit: impl FnOnce(&Graph, &mut u32) -> Result<T, E>,
    ) -> Result<Prepared<'a, T>, E> {
        self.validate()?;
        let admitted = admit(self.graph, self.work)?;
        Ok(Prepared { tx: self, admitted })
    }

    fn validate(&mut self) -> Result<(), Error> {
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        if self.depth != 0 || !self.pending.is_empty() {
            return Err(Error::InvalidHandle);
        }
        // Fresh rows only define expressions over older rows. Only an
        // equality can restrict a previously consistent system.
        if self.graph.constraints.len() != self.equalities {
            self.check_effects()?;
        }
        Ok(())
    }

    /// An ignored failure still aborts the whole batch.
    pub fn commit(self) -> Result<(), Error> {
        self.prepare(|_, _| Ok(())).map(Prepared::begin_evaluation)
    }

    fn attempt<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let result = f(self);
        self.failure = result.as_ref().err().cloned();
        result
    }

    fn step(&mut self) -> Result<(), Error> {
        *self.work = self.work.checked_sub(1).ok_or(Error::WorkLimit)?;
        Ok(())
    }

    fn node(&self, id: Ty) -> Result<Node, Error> {
        self.graph.node(id)
    }

    pub(crate) fn charge(&mut self, units: usize) -> Result<(), Error> {
        self.attempt(|tx| effects::charge(tx.work, units))
    }

    pub(crate) fn node_count(&self) -> usize {
        self.graph.nodes.len()
    }

    /// Pending integer constraints never escape the checking boundary.
    /// Mark the fresh node before any merge can attach it to an older root.
    pub(crate) fn integer_variable(&mut self) -> Result<Ty, Error> {
        let id = self.alloc(Shape::Variable)?;
        self.graph.nodes[id.index as usize].integer_only = true;
        Ok(id)
    }

    // Before freezing, an unconstrained integer class becomes i32 in place.
    // Avoid a synthetic unification and an extra graph node per literal.
    pub(crate) fn finish_integer(&mut self, ty: Ty) -> Result<IntegerKind, Error> {
        self.attempt(|tx| {
            let (root, node) = tx.find(ty)?;
            if let Shape::Integer(kind) = node.shape {
                return Ok(kind);
            }
            if !node.integer_only || node.shape != Shape::Variable {
                return Err(Error::InvalidHandle);
            }
            if (root.index as usize) < tx.start {
                push(
                    &mut tx.trail,
                    Undo {
                        root,
                        child: root,
                        shape: node.shape,
                        rank: node.rank,
                        requirement: node.requirement,
                        integer_only: node.integer_only,
                    },
                )?;
            }
            let node = &mut tx.graph.nodes[root.index as usize];
            node.shape = Shape::I32;
            node.integer_only = false;
            // All integer leaves support structural equality.
            node.requirement = Requirement::None;
            Ok(IntegerKind::I32)
        })
    }

    /// Report a pending integer as its default for a non-callable diagnostic.
    pub(crate) fn resolve_callee(&mut self, ty: Ty) -> Result<(Ty, Shape), Error> {
        self.attempt(|tx| {
            let (root, node) = tx.find(ty)?;
            Ok((
                root,
                if node.integer_only {
                    Shape::I32
                } else {
                    node.shape
                },
            ))
        })
    }

    /// Map allocation queues a key obligation. Discharge it with
    /// [Self::check_equality] before freezing a scheme or committing.
    pub fn alloc(&mut self, shape: Shape) -> Result<Ty, Error> {
        if let Shape::Map(key, _) = shape {
            self.require_key(key)?;
        }
        self.alloc_validated(shape)
    }

    // Only for shapes whose key requirements were already established by
    // the checker, a declaration template or a frozen scheme.
    pub(crate) fn alloc_validated(&mut self, shape: Shape) -> Result<Ty, Error> {
        self.attempt(|tx| {
            tx.step()?;
            match shape {
                Shape::Option(t) | Shape::List(t) => {
                    tx.node(t)?;
                }
                Shape::Map(left, right) | Shape::Pair(left, right) => {
                    tx.node(left)?;
                    tx.node(right)?;
                }
                Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                    let args = tx.graph.args(arguments)?;
                    if matches!(shape, Shape::Tuple(_)) && args.len() < 3 {
                        return Err(Error::InvalidHandle);
                    }
                    // Handles were validated when this immutable set was stored.
                }
                Shape::Arrow {
                    argument,
                    result,
                    latent,
                } => {
                    tx.row(latent)?;
                    tx.node(argument)?;
                    tx.node(result)?;
                }
                _ => {}
            }
            if tx.graph.nodes.len() == MAX_NODES {
                return Err(Error::NodeLimit);
            }
            let id = Ty {
                index: tx.graph.nodes.len() as u32,
                birth: tx.birth,
            };
            push(
                &mut tx.graph.nodes,
                Node {
                    parent: id,
                    rank: 0,
                    shape,
                    birth: tx.birth,
                    requirement: Requirement::None,
                    integer_only: false,
                    visit: 0,
                },
            )?;
            Ok(id)
        })
    }

    fn push_arguments(&mut self, arguments: &[Ty]) -> Result<ArgumentSetId, Error> {
        self.attempt(|tx| {
            tx.step()?;
            let start = tx.graph.arguments.len();
            let end = start.checked_add(arguments.len()).ok_or(Error::NodeLimit)?;
            if end > MAX_NODES || tx.graph.argument_sets.len() == MAX_NODES {
                return Err(Error::NodeLimit);
            }
            tx.charge(arguments.len())?;
            for &argument in arguments {
                tx.node(argument)?;
            }
            tx.graph
                .arguments
                .try_reserve(arguments.len())
                .map_err(|_| Error::Allocation)?;
            let id = ArgumentSetId {
                index: tx.graph.argument_sets.len() as u32,
                birth: tx.birth,
            };
            push(
                &mut tx.graph.argument_sets,
                (id.birth, start as u32..end as u32),
            )?;
            tx.graph.arguments.extend_from_slice(arguments);
            Ok(id)
        })
    }

    /// Keep the compact pair shape for arity two.
    pub fn alloc_tuple(&mut self, arguments: &[Ty]) -> Result<Ty, Error> {
        match arguments {
            [] | [_] => self.attempt(|_| Err(Error::InvalidHandle)),
            [left, right] => self.alloc(Shape::Pair(*left, *right)),
            _ => {
                let id = self.push_arguments(arguments)?;
                self.alloc(Shape::Tuple(id))
            }
        }
    }

    /// Build a nominal application from already validated arguments. A
    /// declaration ID alone cannot check arity or parameter requirements.
    /// Use [TypeDeclaration::instantiate] to obtain a constructor instance.
    pub fn alloc_nominal(
        &mut self,
        declaration: DeclarationId,
        arguments: &[Ty],
    ) -> Result<Ty, Error> {
        let arguments = self.push_arguments(arguments)?;
        self.alloc(Shape::Nominal {
            declaration,
            arguments,
        })
    }

    /// Imported nominal applications can survive the current submission,
    /// including through refinements of older weak variables.
    pub(crate) fn mentions_group(&mut self, group: DeclarationId) -> Result<bool, Error> {
        self.charge(self.graph.nodes.len() - self.start)?;
        Ok(self.graph.nodes[self.start..].iter().any(|node| {
            matches!(node.shape, Shape::Nominal { declaration, .. } if declaration.same_group(group))
        }))
    }

    /// Enqueue one comparison. Concrete refinements of constrained variables
    /// enqueue the same obligation in solve, including on imported instances.
    pub(crate) fn require_equality(&mut self, ty: Ty) -> Result<(), Error> {
        self.attempt(|tx| {
            tx.step()?;
            tx.node(ty)?;
            push(&mut tx.pending, (ty, Requirement::Equality))
        })
    }

    /// New parameters cannot alias a published variable, so rollback
    /// discards their initial requirement with the node itself.
    pub(crate) fn fresh_key(&mut self) -> Result<Ty, Error> {
        let ty = self.alloc(Shape::Variable)?;
        self.graph.nodes[ty.index as usize].requirement = Requirement::Key;
        Ok(ty)
    }

    /// Record that a type must be usable as a map key. This implies equality
    /// today and keeps a distinct obligation for future key restrictions.
    pub(crate) fn require_key(&mut self, ty: Ty) -> Result<(), Error> {
        self.attempt(|tx| {
            tx.step()?;
            tx.node(ty)?;
            push(&mut tx.pending, (ty, Requirement::Key))
        })
    }

    /// Resolve queued obligations under the checker's visibility rules. Only
    /// variables need a persistent requirement. A later refinement transfers
    /// that requirement to the components selected by the concrete shape.
    ///
    /// Call after refining constrained parameters and before freezing or
    /// committing. Return the declaration's `public_equality` for imports,
    /// its defining `equality` for local types, or `None` if inaccessible.
    /// A false result leaves a pending obligation and blocks publication.
    pub fn check_equality<'s>(
        &mut self,
        mut summary: impl FnMut(DeclarationId, &mut u32) -> Result<Option<&'s EqualitySummary>, Error>,
    ) -> Result<bool, Error> {
        self.attempt(|tx| {
            if tx.pending.is_empty() {
                return Ok(true);
            }
            let epoch = tx.next_epoch()?;
            while let Some((ty, requirement)) = tx.pending.pop() {
                let (root, node) = tx.find(ty)?;
                // next_epoch reserves two marks. A key visit also satisfies
                // equality, while an equality visit must allow a later key visit.
                let mark = epoch + u64::from(requirement == Requirement::Key);
                if node.visit >= mark {
                    continue;
                }
                tx.graph.nodes[root.index as usize].visit = mark;
                match node.shape {
                    Shape::Variable => {
                        if node.requirement < requirement {
                            // Even an older weak variable may become constrained
                            // without a merge. Log its previous state for rollback.
                            push(
                                &mut tx.trail,
                                Undo {
                                    root,
                                    child: root,
                                    shape: node.shape,
                                    rank: node.rank,
                                    requirement: node.requirement,
                                    integer_only: node.integer_only,
                                },
                            )?;
                            tx.graph.nodes[root.index as usize].requirement = requirement;
                        }
                    }
                    Shape::Unit
                    | Shape::Integer(_)
                    | Shape::Bool
                    | Shape::String
                    | Shape::Bytes => {}
                    Shape::Arrow { .. } => {
                        tx.pending.push((root, requirement));
                        return Ok(false);
                    }
                    Shape::Option(t) | Shape::List(t) => {
                        push(&mut tx.pending, (t, requirement))?;
                    }
                    Shape::Pair(x, y) | Shape::Map(x, y) => {
                        push(&mut tx.pending, (y, requirement))?;
                        push(&mut tx.pending, (x, requirement))?;
                    }
                    Shape::Tuple(id) => {
                        let args = tx.graph.args(id)?;
                        charge(tx.work, args.len())?;
                        for &t in args.iter().rev() {
                            push(&mut tx.pending, (t, requirement))?;
                        }
                    }
                    Shape::Nominal {
                        declaration,
                        arguments,
                    } => {
                        let Some(info) = summary(declaration, tx.work)?.filter(|s| s.comparable)
                        else {
                            tx.pending.push((root, requirement));
                            return Ok(false);
                        };
                        let args = tx.graph.args(arguments)?;
                        charge(tx.work, info.parameters.len())?;
                        for &slot in info.parameters.iter().rev() {
                            let t = *args.get(slot as usize).ok_or(Error::InvalidHandle)?;
                            push(&mut tx.pending, (t, requirement))?;
                        }
                    }
                }
            }
            Ok(true)
        })
    }

    // A matched component can carry its own latent arrow occurrence.
    // Prefer original children even if another constructor won a merge.
    pub(crate) fn pattern_shape(&mut self, ty: Ty) -> Result<Shape, Error> {
        self.attempt(|tx| {
            tx.step()?;
            match tx.node(ty)?.shape {
                Shape::Variable => Ok(tx.find(ty)?.1.shape),
                shape => Ok(shape),
            }
        })
    }

    pub fn resolve(&mut self, ty: Ty) -> Result<(Ty, Shape), Error> {
        self.attempt(|tx| tx.find(ty).map(|(root, node)| (root, node.shape)))
    }

    fn find(&mut self, id: Ty) -> Result<(Ty, Node), Error> {
        self.graph.find(id, self.work)
    }

    /// Unify the value types. Preserve every nontrivial latent row equation
    /// at the supplied source span. Never compare expression evaluation rows.
    pub fn unify(
        &mut self,
        expected: Ty,
        actual: Ty,
        origin: impl Into<Origin>,
    ) -> Result<(), Error> {
        self.attempt(|tx| tx.solve(expected, actual, origin.into()))
    }

    fn solve(&mut self, expected: Ty, actual: Ty, origin: Origin) -> Result<(), Error> {
        use Shape::*;
        push(&mut self.equations, (expected, actual))?;
        let before = self.trail.len();
        while let Some((a, b)) = self.equations.pop() {
            let (a, left) = self.find(a)?;
            let (b, right) = self.find(b)?;
            if a == b {
                continue;
            }
            // Reject a noninteger at the original unification site. A later
            // unresolved name must not hide an invalid arithmetic operand.
            if left.integer_only && !matches!(right.shape, Variable | Integer(_)) {
                return Err(Error::Mismatch {
                    expected: Constructor::I32,
                    actual: right.shape.constructor(),
                });
            }
            if right.integer_only && !matches!(left.shape, Variable | Integer(_)) {
                return Err(Error::Mismatch {
                    expected: left.shape.constructor(),
                    actual: Constructor::I32,
                });
            }
            match (left.shape, right.shape) {
                (Variable, _)
                | (_, Variable)
                | (Unit, Unit)
                | (Bool, Bool)
                | (String, String)
                | (Bytes, Bytes) => {}
                (Integer(left_kind), Integer(right_kind)) if left_kind == right_kind => {}
                (Option(x), Option(y)) | (List(x), List(y)) => push(&mut self.equations, (x, y))?,
                (Tuple(x), Tuple(y))
                | (Nominal { arguments: x, .. }, Nominal { arguments: y, .. }) => {
                    let xs = self.graph.args(x)?;
                    let ys = self.graph.args(y)?;
                    let expected = left.shape.constructor();
                    let actual = right.shape.constructor();
                    if expected != actual || xs.len() != ys.len() {
                        return Err(Error::Mismatch { expected, actual });
                    }
                    charge(self.work, xs.len())?;
                    for (&l, &r) in xs.iter().zip(ys).rev() {
                        push(&mut self.equations, (l, r))?;
                    }
                }
                (Pair(x, y), Pair(u, v)) | (Map(x, y), Map(u, v)) => {
                    // LIFO: match corresponding left fields first.
                    push(&mut self.equations, (y, v))?;
                    push(&mut self.equations, (x, u))?;
                }
                (
                    Arrow {
                        argument: x,
                        latent: l,
                        result: r,
                    },
                    Arrow {
                        argument: y,
                        latent: m,
                        result: s,
                    },
                ) => {
                    self.record_equality(l, m, origin.clone(), false)?;
                    push(&mut self.equations, (r, s))?;
                    push(&mut self.equations, (x, y))?;
                }
                (x, y) => {
                    return Err(Error::Mismatch {
                        expected: x.constructor(),
                        actual: y.constructor(),
                    })
                }
            }

            // Merge before visiting children. Each distinct merge removes
            // one root, even for a shared graph or a tentative cycle.
            let (root, winner, child, loser) = if left.rank >= right.rank {
                (a, left, b, right)
            } else {
                (b, right, a, left)
            };
            // Log each merge before either write. Guarded planning checks
            // both the loser and the winner's *previous* shape, including
            // child merges. A nonvariable winner must keep its shape.
            push(
                &mut self.trail,
                Undo {
                    child,
                    root,
                    rank: winner.rank,
                    shape: winner.shape,
                    requirement: winner.requirement,
                    integer_only: winner.integer_only,
                },
            )?;
            self.graph.nodes[child.index as usize].parent = root;
            let node = &mut self.graph.nodes[root.index as usize];
            node.rank += u8::from(winner.rank == loser.rank);
            if node.shape == Variable {
                node.shape = loser.shape;
            }
            node.integer_only =
                node.shape == Variable && (winner.integer_only || loser.integer_only);
            node.requirement = winner.requirement.max(loser.requirement);
            if node.requirement != Requirement::None && node.shape != Variable {
                let requirement = node.requirement;
                node.requirement = Requirement::None;
                push(&mut self.pending, (root, requirement))?;
            }
        }
        if self.trail.len() != before {
            self.check_finite(expected)?;
        }
        Ok(())
    }

    fn next_epoch(&mut self) -> Result<u64, Error> {
        self.graph.epoch = self
            .graph
            .epoch
            .checked_add(2)
            .ok_or(Error::IdentityLimit)?;
        Ok(self.graph.epoch)
    }

    // After decomposition both sides have the same children modulo find.
    // Every changed class is reachable from the original equation. Any
    // newly created cycle must pass through one of these classes.
    fn check_finite(&mut self, root: Ty) -> Result<(), Error> {
        let active = self.next_epoch()?;
        push(&mut self.visits, (root, false))?;
        while let Some((id, leaving)) = self.visits.pop() {
            if leaving {
                self.step()?;
                self.graph.nodes[id.index as usize].visit = active + 1;
                continue;
            }
            let (id, node) = self.find(id)?;
            if node.visit == active {
                return Err(Error::InfiniteType);
            }
            if node.visit == active + 1 {
                continue;
            }
            self.graph.nodes[id.index as usize].visit = active;
            push(&mut self.visits, (id, true))?;
            match node.shape {
                Shape::Option(t) | Shape::List(t) => push(&mut self.visits, (t, false))?,
                Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                    let args = self.graph.args(arguments)?;
                    charge(self.work, args.len())?;
                    for &child in args {
                        push(&mut self.visits, (child, false))?;
                    }
                }
                Shape::Map(left, right)
                | Shape::Pair(left, right)
                | Shape::Arrow {
                    argument: left,
                    result: right,
                    ..
                } => {
                    push(&mut self.visits, (right, false))?;
                    push(&mut self.visits, (left, false))?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}
