//! Set equations with fixed exclusions. Keep the expressions and equalities, never the
//! scratch assignment used to establish consistency.
use super::{push, Error, Graph, ReplayEvidence, Row, RowEquality, Transaction};
use crate::{numeric::NumericFailure, Operation, Span};

pub const MAX_ROWS: usize = 1 << 16;
pub const MAX_EQUALITIES: usize = 1 << 17;
pub const MAX_LABELS: usize = u32::BITS as usize;
pub const MAX_LABEL_BYTES: usize = 256;
pub const MAX_EVIDENCE: usize = 16;

/// The caller identifies the source revision. A bare span refers to source 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub source: u32,
    pub span: Span,
}

impl From<Span> for Origin {
    fn from(span: Span) -> Self {
        Self { source: 0, span }
    }
}

/// The defining declaration, independent of the consumer's vocabulary,
/// diagnostic revision, classification or runtime dispatch tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AbortId(pub super::DeclarationId);

/// Identity supplied by the compiler-owned numeric declaration, never
/// reconstructed by parsing the displayed fail(...) label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FailureId {
    Numeric(NumericFailure),
}

impl FailureId {
    pub fn name(self) -> &'static str {
        use NumericFailure::*;
        match self {
            Self::Numeric(Overflow) => "Overflow",
            Self::Numeric(DivisionByZero) => "DivisionByZero",
            Self::Numeric(PrecisionLoss) => "PrecisionLoss",
            Self::Numeric(InvalidInteger) => "InvalidInteger",
            Self::Numeric(InvalidBounds) => "InvalidBounds",
        }
    }
}

/// A typed transfer key. Equality selects an individual arm. Failure
/// classification permits attempt to select a closed group of alternatives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExitId {
    Abort(AbortId),
    Failure(FailureId),
}

#[derive(Clone, Debug, Eq)]
pub struct Label {
    // Keep the ordinary path and its single fallible allocation. For a
    // nominal label the text is diagnostic only.
    text: String,
    key: StoredKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StoredKey {
    Named(Option<u16>),
    Abort(Box<[AbortId; 1]>),
    Failure(FailureId),
}

impl PartialEq for Label {
    fn eq(&self, other: &Self) -> bool {
        self.matches(other.name(), other.argument(), other.exit_id())
    }
}

impl Label {
    fn matches(&self, name: &str, argument: Option<&str>, id: Option<ExitId>) -> bool {
        self.exit_id() == id
            && (id.is_some() || (self.name() == name && self.argument() == argument))
    }

    pub fn name(&self) -> &str {
        match self.key {
            StoredKey::Failure(_) => "fail",
            StoredKey::Named(Some(split)) => &self.text[..usize::from(split)],
            _ => &self.text,
        }
    }

    pub fn argument(&self) -> Option<&str> {
        match self.key {
            StoredKey::Failure(id) => Some(id.name()),
            StoredKey::Named(Some(split)) => Some(&self.text[usize::from(split)..]),
            _ => None,
        }
    }

    pub fn abort_id(&self) -> Option<AbortId> {
        match self.exit_id() {
            Some(ExitId::Abort(id)) => Some(id),
            _ => None,
        }
    }

    pub fn failure_id(&self) -> Option<FailureId> {
        match self.exit_id() {
            Some(ExitId::Failure(id)) => Some(id),
            _ => None,
        }
    }

    pub fn exit_id(&self) -> Option<ExitId> {
        match &self.key {
            StoredKey::Abort(id) => Some(ExitId::Abort(id[0])),
            StoredKey::Failure(id) => Some(ExitId::Failure(*id)),
            StoredKey::Named(_) => None,
        }
    }

    fn copy(name: &str, argument: Option<&str>, id: Option<ExitId>) -> Result<Self, Error> {
        // Numeric declarations already own static diagnostic spellings.
        if let Some(ExitId::Failure(failure)) = id {
            return Ok(Self {
                text: String::new(),
                key: StoredKey::Failure(failure),
            });
        }
        let mut text = String::new();
        text.try_reserve_exact(name.len() + argument.map_or(0, str::len))
            .map_err(|_| Error::Allocation)?;
        text.push_str(name);
        if let Some(arg) = argument {
            text.push_str(arg);
        }
        let mut slot = Vec::new();
        if matches!(id, Some(ExitId::Abort(_))) {
            slot.try_reserve_exact(1).map_err(|_| Error::Allocation)?;
        }
        Ok(Self {
            text,
            key: StoredKey::from_reserved(id, argument.map(|_| name.len()), slot),
        })
    }
}

impl StoredKey {
    // A separate 16-byte allocation only for nominal keys keeps Conflict
    // within its inline error budget. The caller reserves exactly one
    // element before propagation so boxing cannot require another allocation.
    fn from_reserved(id: Option<ExitId>, split: Option<usize>, mut slot: Vec<AbortId>) -> Self {
        match id {
            None => {
                const {
                    assert!(MAX_LABEL_BYTES <= u16::MAX as usize);
                }
                Self::Named(split.map(|i| i as u16))
            }
            Some(ExitId::Failure(failure)) => Self::Failure(failure),
            Some(ExitId::Abort(id)) => {
                debug_assert_eq!(slot.capacity(), 1);
                slot.push(id);
                Self::Abort(slot.into_boxed_slice().try_into().expect("one abort ID"))
            }
        }
    }
}

/// A proof of absence in preorder. Equality and AbsentResult have one
/// premise, BothAbsent has two, and Fixed and Discharge are leaves.
/// Forwarded has one premise across an unhandled label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub label: Label,
    /// Newest equality in the causal proof, even if its step was truncated.
    pub primary: Origin,
    pub required: Origin,
    pub absence: Vec<Step>,
    pub truncated: bool,
}

impl Conflict {
    /// A selected explicit restriction from the entire causal derivation.
    /// The first step is mandatory. Optional steps need not reach the pin.
    pub fn pin(&self) -> Option<&Pin> {
        self.absence.first()?.pin.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub origin: Origin,
    pub replay: Option<ReplayEvidence>,
    /// More than one distinct pin equation contributed to this derivation.
    /// A different derivation can select different pins.
    pub multiple: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// The origin anchors a derived inclusion or one of its unions.
    pub derived: bool,
    /// Selected explicit pin in this subproof, independently of `replay`.
    pub pin: Option<Pin>,
    pub reason: Reason,
    /// Newest replayed equality in this subproof. The first step retains
    /// the link for the whole conflict even if optional detail runs out.
    pub replay: Option<ReplayEvidence>,
    pub origin: Origin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Discharge,
    Forwarded,
    Fixed,
    Equality,
    AbsentResult,
    BothAbsent,
}

pub(super) struct EffectRow {
    birth: u32,
    kind: Kind,
}

impl EffectRow {
    pub(super) fn constant(&self) -> Option<u32> {
        match self.kind {
            Kind::Fixed(set, _) => Some(set),
            _ => None,
        }
    }

    pub(super) fn operands(&self) -> Option<[usize; 2]> {
        match self.kind {
            Kind::Union(a, b, ..) => Some([a as usize, b as usize]),
            _ => None,
        }
    }

    // Unlike the union-only optimization classifiers, dependency walks
    // must follow the protected computation through a difference.
    pub(super) fn dependencies(&self) -> Option<[usize; 2]> {
        match self.kind {
            Kind::Difference(input, handled, _) => Some([input as usize, handled as usize]),
            _ => self.operands(),
        }
    }

    pub(super) fn derived(&self) -> bool {
        matches!(self.kind, Kind::Union(_, _, _, true))
    }

    pub(super) fn unknown(&self) -> bool {
        matches!(self.kind, Kind::Unknown)
    }

    pub(super) fn fixed(&self) -> bool {
        matches!(self.kind, Kind::Fixed(..))
    }

    pub(super) fn references(&self, row: Row) -> bool {
        matches!(self.kind, Kind::Union(a, b, ..) | Kind::Difference(a,b,_) if row.index == a || row.index == b)
    }

    pub(super) fn handle(&self, index: usize) -> Row {
        Row {
            index: index as u32,
            birth: self.birth,
        }
    }
}

enum Kind {
    Difference(u32, u32, Origin),
    Unknown,
    Fixed(u32, Origin),
    Union(u32, u32, Origin, bool),
}

/// One layer of a retained expression, independent of any satisfying assignment.
pub enum RowExpr<'a> {
    /// Protected evaluation minus a fixed set of handled labels.
    Difference(Row, Row, &'a Origin),
    Unknown,
    Fixed(Labels<'a>, &'a Origin),
    Union(Row, Row, &'a Origin),
}

/// Borrowed members of a fixed set, in unspecified order.
pub struct Labels<'a> {
    vocabulary: &'a [Label],
    remaining: u32,
}

impl<'a> Iterator for Labels<'a> {
    type Item = &'a Label;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let index = self.remaining.trailing_zeros();
        self.remaining &= self.remaining - 1;
        Some(&self.vocabulary[index as usize])
    }
}

impl Graph {
    pub(super) fn pinned(&self, index: usize) -> bool {
        self.pins[index / 64] & (1 << (index % 64)) != 0
    }
    pub(super) fn row(&self, id: Row) -> Result<&EffectRow, Error> {
        self.rows
            .get(id.index as usize)
            .filter(|row| row.birth == id.birth)
            .ok_or(Error::InvalidHandle)
    }

    fn check_inspection(&self, id: Row, work: &mut u32) -> Result<(), Error> {
        charge(work, 1)?;
        if let Kind::Fixed(set, _) = self.row(id)?.kind {
            charge(work, set.count_ones() as usize)?;
        }
        Ok(())
    }

    /// Inspect one row in a committed or prepared graph, charging its distinct labels.
    pub fn inspect(&self, id: Row, work: &mut u32) -> Result<RowExpr<'_>, Error> {
        self.check_inspection(id, work)?;
        Ok(self.expression(id))
    }

    pub(crate) fn row_expression(&self, id: Row) -> Result<RowExpr<'_>, Error> {
        self.row(id)?;
        Ok(self.expression(id))
    }

    pub(crate) fn pinned_equality(&self, index: usize) -> bool {
        index < self.constraints.len() && self.pinned(index)
    }

    pub(crate) fn row_table_len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn row_derived_flag(&self, id: Row) -> bool {
        self.row(id).map(|row| row.derived()).unwrap_or(false)
    }

    fn expression(&self, id: Row) -> RowExpr<'_> {
        // Union creation validated both earlier rows. Rollback cannot remove
        // either while retaining the union. Each has its own birth stamp.
        let rows = &self.rows;
        let operand = |index: u32| rows[index as usize].handle(index as usize);
        match &rows[id.index as usize].kind {
            Kind::Unknown => RowExpr::Unknown,
            Kind::Difference(a, b, site) => RowExpr::Difference(operand(*a), operand(*b), site),
            Kind::Fixed(set, origin) => RowExpr::Fixed(
                Labels {
                    vocabulary: &self.labels,
                    remaining: *set,
                },
                origin,
            ),
            Kind::Union(a, b, origin, _) => RowExpr::Union(operand(*a), operand(*b), origin),
        }
    }
}

impl Transaction<'_> {
    pub(super) fn row(&self, id: Row) -> Result<&EffectRow, Error> {
        self.graph.row(id)
    }

    /// Charge one step for the row and prepay one per distinct label.
    /// Callers following unions can deduplicate by Row before inspecting.
    pub fn inspect(&mut self, id: Row) -> Result<RowExpr<'_>, Error> {
        self.attempt(|tx| tx.graph.check_inspection(id, tx.work))?;
        Ok(self.graph.expression(id))
    }

    fn add_row(&mut self, kind: Kind) -> Result<Row, Error> {
        self.step()?;
        let index = self.graph.rows.len();
        if index == MAX_ROWS {
            return Err(Error::RowLimit);
        }
        let birth = self.birth;
        push(&mut self.graph.rows, EffectRow { birth, kind })?;
        Ok(Row {
            index: index as u32,
            birth,
        })
    }

    pub fn unknown(&mut self) -> Result<Row, Error> {
        self.attempt(|tx| {
            let row = tx.add_row(Kind::Unknown)?;
            tx.stats.unknowns += 1;
            Ok(row)
        })
    }

    /// The graph owns the complete label vocabulary, including declarations
    /// and constants introduced by later refinements.
    fn intern(
        &mut self,
        name: &str,
        argument: Option<&str>,
        id: Option<ExitId>,
    ) -> Result<u32, Error> {
        self.step()?;
        if name.len().saturating_add(argument.map_or(0, str::len)) > MAX_LABEL_BYTES {
            return Err(Error::LabelSizeLimit);
        }
        let labels = &self.graph.labels;
        for (i, label) in labels.iter().enumerate() {
            charge(self.work, 1)?;
            if label.matches(name, argument, id) {
                return Ok(1 << i);
            }
        }
        let i = labels.len();
        if i == MAX_LABELS {
            return Err(Error::LabelLimit);
        }
        push(&mut self.graph.labels, Label::copy(name, argument, id)?)?;
        Ok(1 << i)
    }

    pub fn concrete<'a>(
        &mut self,
        labels: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
        origin: impl Into<Origin>,
    ) -> Result<Row, Error> {
        self.attempt(|tx| {
            let mut set = 0;
            for (name, argument) in labels {
                set |= tx.intern(name, argument, None)?;
            }
            tx.add_row(Kind::Fixed(set, origin.into()))
        })
    }

    /// Construct a fixed row from resolved abort declarations. An alias
    /// keeps its defining key even if the use site spells it differently.
    pub fn aborts<'a>(
        &mut self,
        declarations: impl IntoIterator<Item = (AbortId, &'a str)>,
        origin: impl Into<Origin>,
    ) -> Result<Row, Error> {
        self.attempt(|tx| {
            let mut set = 0;
            for (id, name) in declarations {
                set |= tx.intern(name, None, Some(ExitId::Abort(id)))?;
            }
            tx.add_row(Kind::Fixed(set, origin.into()))
        })
    }

    /// Each numeric failure carries unit. A textual label with the same
    /// spelling belongs to the ordinary vocabulary and cannot catch it.
    pub fn failures(
        &mut self,
        failures: impl IntoIterator<Item = FailureId>,
        origin: impl Into<Origin>,
    ) -> Result<Row, Error> {
        self.attempt(|tx| {
            let mut set = 0;
            for id in failures {
                set |= tx.intern("fail", Some(id.name()), Some(ExitId::Failure(id)))?;
            }
            tx.add_row(Kind::Fixed(set, origin.into()))
        })
    }

    pub(super) fn import_fixed(&mut self, labels: Labels<'_>, site: Origin) -> Result<Row, Error> {
        let mut set = 0;
        for label in labels {
            set |= self.intern(label.name(), label.argument(), label.exit_id())?;
        }
        self.add_row(Kind::Fixed(set, site))
    }

    pub(crate) fn union_derived(
        &mut self,
        left: Row,
        right: Row,
        origin: Origin,
        derived: bool,
    ) -> Result<Row, Error> {
        self.binary(left, right, origin, derived)
    }

    pub fn declared(&mut self, source: u32, op: &Operation) -> Result<Row, Error> {
        self.declared_at(
            op,
            Origin {
                source,
                span: op.effects.span.clone(),
            },
        )
    }

    pub(crate) fn declared_at(&mut self, op: &Operation, site: Origin) -> Result<Row, Error> {
        self.concrete(
            op.effects.value.iter().map(|e| {
                (
                    e.name.value.as_str(),
                    e.argument.as_ref().map(|a| a.value.as_str()),
                )
            }),
            site,
        )
    }

    /// Construct an inspectable binary expression, including during replay.
    /// For accumulating effects with separate occurrence evidence see `join`.
    pub fn union(&mut self, a: Row, b: Row, origin: impl Into<Origin>) -> Result<Row, Error> {
        self.binary(a, b, origin.into(), false)
    }

    pub(super) fn binary(
        &mut self,
        a: Row,
        b: Row,
        origin: Origin,
        derived: bool,
    ) -> Result<Row, Error> {
        self.attempt(|tx| {
            tx.row(a)?;
            tx.row(b)?;
            let row = tx.add_row(Kind::Union(a.index, b.index, origin, derived))?;
            tx.stats.physical_unions += 1;
            Ok(row)
        })
    }

    /// Discharge only the protected evaluation. Join the handler arms and
    /// any effects from outside the handler separately. Keep the relation
    /// symbolic so later instantiation can introduce new labels.
    pub fn discharge(
        &mut self,
        input: Row,
        handled: Row,
        origin: impl Into<Origin>,
    ) -> Result<Row, Error> {
        self.attempt(|tx| {
            tx.row(input)?;
            if !tx.row(handled)?.fixed() {
                return Err(Error::InvalidHandle);
            }
            tx.add_row(Kind::Difference(input.index, handled.index, origin.into()))
        })
    }

    pub fn equal(&mut self, left: Row, right: Row, origin: impl Into<Origin>) -> Result<(), Error> {
        self.attempt(|tx| tx.record_equality(left, right, origin.into(), false))
    }

    /// Record an explicit purity requirement. Use ordinary equality with
    /// an empty fixed row for inferred emptiness.
    pub fn pure(&mut self, row: Row, origin: impl Into<Origin>) -> Result<(), Error> {
        let origin = origin.into();
        let empty = self.concrete([], origin.clone())?;
        self.attempt(|tx| tx.record_equality(row, empty, origin, true))
    }

    pub(super) fn record_equality(
        &mut self,
        left: Row,
        right: Row,
        origin: Origin,
        pin: bool,
    ) -> Result<(), Error> {
        self.step()?;
        self.row(left)?;
        self.row(right)?;
        if left == right {
            return Ok(());
        }
        if self.graph.constraints.len() == MAX_EQUALITIES {
            return Err(Error::EqualityLimit);
        }
        // One bit per equation. Write both values explicitly because rollback
        // can leave an abandoned bit in the last live word.
        let index = self.graph.constraints.len();
        if index.is_multiple_of(64) {
            push(&mut self.graph.pins, 0)?;
        }
        let word = &mut self.graph.pins[index / 64];
        let bit = 1 << (index % 64);
        if pin {
            *word |= bit;
        } else {
            *word &= !bit;
        }
        push(
            &mut self.graph.constraints,
            RowEquality {
                left,
                right,
                origin,
            },
        )
    }

    pub(super) fn check_effects(&mut self) -> Result<(), Error> {
        let graph = &*self.graph;
        // Without positive constants the all-empty model always exists.
        // Keep even those equations for the next label introduced.
        if graph.labels.is_empty() {
            return Ok(());
        }
        let mut solver = Solver::new(graph, self.work)?;
        for (i, label) in graph.labels.iter().enumerate() {
            solver.check(1 << i, label)?;
        }
        Ok(())
    }
}

pub(crate) fn charge(work: &mut u32, units: usize) -> Result<(), Error> {
    let units = u32::try_from(units).map_err(|_| Error::WorkLimit)?;
    if *work < units {
        *work = 0;
        return Err(Error::WorkLimit);
    }
    *work -= units;
    Ok(())
}

#[derive(Clone, Copy)]
enum Cause {
    Discharge,
    Forwarded(u32),
    Fixed,
    Equality(u32),
    AbsentResult(u32),
    BothAbsent,
}

// One-based equality indices bounded by MAX_EQUALITIES. Zero means absent.
#[derive(Clone, Copy, Default)]
struct Causes {
    latest: u32,
    replay: u32,
    pin: u32,
}

impl Causes {
    // Keep the flag in a spare bit instead of padding every solver row.
    const MULTIPLE: u32 = 1 << 31;

    fn combine(self, other: Self) -> Self {
        const { assert!(MAX_EQUALITIES < Causes::MULTIPLE as usize) };
        let a = self.pin & !Self::MULTIPLE;
        let b = other.pin & !Self::MULTIPLE;
        let multiple = (self.pin | other.pin) & Self::MULTIPLE != 0 || (a != 0 && b != 0 && a != b);
        Self {
            latest: self.latest.max(other.latest),
            replay: self.replay.max(other.replay),
            pin: a.max(b) | if multiple { Self::MULTIPLE } else { 0 },
        }
    }
}

struct State {
    head: Option<usize>,
    absent: Option<Cause>,
    causes: Causes,
}

#[derive(Clone, Copy)]
enum Watch {
    Difference(u32),
    Equality(u32),
    Union(u32),
}

struct Link {
    watch: Watch,
    next: Option<usize>,
}

struct Solver<'a> {
    graph: &'a Graph,
    work: &'a mut u32,
    state: Vec<State>,
    links: Vec<Link>,
    pending: Vec<u32>,
    label_text: String,
    label_id: Vec<AbortId>,
    steps: Vec<Step>,
}

impl<'a> Solver<'a> {
    fn new(graph: &'a Graph, work: &'a mut u32) -> Result<Self, Error> {
        let n = graph.rows.len();
        // Prepay initialization, adjacency construction and both mandatory
        // evidence reservations. Each binary expression or equality has two watched operands.
        charge(work, n + graph.constraints.len() + 2)?;
        let mut solver = Self {
            graph,
            work,
            state: Vec::new(),
            links: Vec::new(),
            pending: Vec::new(),
            label_text: String::new(),
            label_id: Vec::new(),
            steps: Vec::new(),
        };
        // Admit the largest typed label and the mandatory proof root before
        // propagation. Its conflicting pop pays for both bounded copies.
        if graph.labels.iter().any(|label| label.abort_id().is_some()) {
            charge(solver.work, 1)?;
            solver
                .label_id
                .try_reserve_exact(1)
                .map_err(|_| Error::Allocation)?;
        }
        solver
            .label_text
            .try_reserve_exact(MAX_LABEL_BYTES)
            .map_err(|_| Error::Allocation)?;
        solver
            .steps
            .try_reserve_exact(1)
            .map_err(|_| Error::Allocation)?;
        solver
            .state
            .try_reserve_exact(n)
            .map_err(|_| Error::Allocation)?;
        // At most n binary expressions. Reserve once so an old edge buffer cannot
        // overlap the full adjacency at the high-water mark.
        solver
            .links
            .try_reserve_exact(2 * (n + graph.constraints.len()))
            .map_err(|_| Error::Allocation)?;
        solver
            .pending
            .try_reserve_exact(n)
            .map_err(|_| Error::Allocation)?;
        solver.state.resize_with(n, || State {
            head: None,
            absent: None,
            causes: Causes::default(),
        });
        for (i, row) in graph.rows.iter().enumerate() {
            if let Kind::Union(a, b, ..) = row.kind {
                solver.watch(a, b, Watch::Union(i as u32))?;
            } else if let Kind::Difference(input, ..) = row.kind {
                solver.watch(input, i as u32, Watch::Difference(i as u32))?;
            }
        }
        for (i, eq) in graph.constraints.iter().enumerate() {
            solver.watch(eq.left.index, eq.right.index, Watch::Equality(i as u32))?;
        }
        Ok(solver)
    }

    // Covering prefixes rely on newest-first watchers, first reasons and LIFO
    // processing. Before changing any of them, revisit the proof in
    // doc/glia/schemes.md#exactness-and-causal-order and the regression
    // equivalent_cover_changes_the_selected_replay in tests/prefix_oracle.rs.
    // Pinned endpoints also depend on seeding every absent constant before
    // draining the newest seed first. See doc/glia/schemes.md#pinned-endpoints
    // and tests/endpoint_oracle.rs for competing reasons.
    fn watch(&mut self, a: u32, b: u32, watch: Watch) -> Result<(), Error> {
        for index in [a, b] {
            let head = &mut self.state[index as usize].head;
            let next = head.replace(self.links.len());
            push(&mut self.links, Link { watch, next })?;
        }
        Ok(())
    }

    fn exclude(&mut self, index: u32, cause: Cause, causes: Causes) {
        let absent = &mut self.state[index as usize].absent;
        // Keep the first cause, including its selected pin. See watch above.
        if absent.is_none() {
            *absent = Some(cause);
            self.state[index as usize].causes = causes;
            // Reserved once for every row. Each row enters at most once.
            self.pending.push(index);
        }
    }

    fn check(&mut self, bit: u32, label: &Label) -> Result<(), Error> {
        charge(self.work, self.state.len())?;
        for (i, row) in self.graph.rows.iter().enumerate() {
            self.state[i].absent = None;
            match row.kind {
                Kind::Fixed(set, _) if set & bit == 0 => {
                    self.exclude(i as u32, Cause::Fixed, Causes::default())
                }
                Kind::Difference(_, handled, _) => {
                    charge(self.work, 1)?;
                    let mask = self.graph.rows[handled as usize]
                        .constant()
                        .expect("fixed handled row");
                    if mask & bit != 0 {
                        self.exclude(i as u32, Cause::Discharge, Causes::default());
                    }
                }
                _ => {}
            }
        }
        // LIFO drains the earliest pin first after newest-first insertion. See watch.
        while let Some(i) = self.pending.pop() {
            charge(self.work, 1)?;
            let causes = self.state[i as usize].causes;
            match &self.graph.rows[i as usize].kind {
                Kind::Fixed(set, origin) if set & bit != 0 => {
                    return Err(Error::Conflict(self.conflict(i, label, origin)));
                }
                // A union without this label excludes it from both inputs.
                Kind::Union(a, b, ..) => {
                    self.exclude(*a, Cause::AbsentResult(i), causes);
                    self.exclude(*b, Cause::AbsentResult(i), causes);
                }
                _ => {}
            }
            let mut cursor = self.state[i as usize].head;
            while let Some(edge) = cursor {
                charge(self.work, 1)?;
                let link = &self.links[edge];
                cursor = link.next;
                match link.watch {
                    Watch::Equality(id) => {
                        let eq = &self.graph.constraints[id as usize];
                        let other = eq.other(i);
                        let edge = Causes {
                            pin: if self.graph.pinned(id as usize) {
                                id + 1
                            } else {
                                0
                            },
                            latest: id + 1,
                            replay: if self.graph.schemes.replayed(id) {
                                id + 1
                            } else {
                                0
                            },
                        };
                        self.exclude(other, Cause::Equality(id), causes.combine(edge));
                    }
                    Watch::Difference(id) => {
                        // Handled labels are absent from the result regardless
                        // of input. All other labels obey equality both ways.
                        let Kind::Difference(input, handled, _) = self.graph.rows[id as usize].kind
                        else {
                            unreachable!()
                        };
                        let mask = self.graph.rows[handled as usize]
                            .constant()
                            .expect("fixed handled row");
                        if mask & bit == 0 {
                            let other = if i == id { input } else { id };
                            self.exclude(other, Cause::Forwarded(id), causes);
                        }
                    }
                    Watch::Union(id) => {
                        let Kind::Union(a, b, ..) = self.graph.rows[id as usize].kind else {
                            unreachable!()
                        };
                        if self.state[a as usize].absent.is_some()
                            && self.state[b as usize].absent.is_some()
                        {
                            let newest = self.state[a as usize]
                                .causes
                                .combine(self.state[b as usize].causes);
                            self.exclude(id, Cause::BothAbsent, newest);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    // Only the first reason for each removal is needed. Walk a bounded
    // prefix even when shared proofs expand exponentially as trees.
    fn conflict(&mut self, root: u32, label: &Label, required: &Origin) -> Conflict {
        // The committed system was consistent. Fresh expressions alone
        // cannot contradict it, so some new equality occurs in this proof.
        let latest = self.state[root as usize].causes.latest - 1;
        let origin = &self.graph.constraints[latest as usize].origin;
        let mut text = std::mem::take(&mut self.label_text);
        text.push_str(&label.text);
        let mut proof = Conflict {
            primary: self
                .graph
                .schemes
                .evidence(latest, origin)
                .map_or_else(|| origin.clone(), |e| e.usage),
            label: Label {
                text,
                key: StoredKey::from_reserved(
                    label.exit_id(),
                    label.argument().map(|_| label.name().len()),
                    std::mem::take(&mut self.label_id),
                ),
            },
            required: required.clone(),
            absence: std::mem::take(&mut self.steps),
            truncated: false,
        };
        let mut todo = [root; MAX_EVIDENCE + 1];
        let mut len = 1;
        while len != 0 {
            // The conflicting pop covers the first step and label copy.
            if proof.absence.len() == MAX_EVIDENCE || (!proof.absence.is_empty() && *self.work == 0)
            {
                proof.truncated = true;
                break;
            }
            if !proof.absence.is_empty() {
                *self.work -= 1;
                if proof.absence.try_reserve(1).is_err() {
                    proof.truncated = true;
                    break;
                }
            }
            len -= 1;
            let i = todo[len];
            let mut visit = |row| {
                todo[len] = row;
                len += 1;
            };
            let causes = self.state[i as usize].causes;
            let evidence = |id: u32| {
                let origin = &self.graph.constraints[id as usize].origin;
                self.graph.schemes.evidence(id, origin)
            };
            let replay = causes.replay.checked_sub(1).and_then(evidence);
            let pin = (causes.pin & !Causes::MULTIPLE)
                .checked_sub(1)
                .map(|id| Pin {
                    origin: self.graph.constraints[id as usize].origin.clone(),
                    replay: evidence(id),
                    multiple: causes.pin & Causes::MULTIPLE != 0,
                });
            let (reason, origin, derived) = match self.state[i as usize].absent.unwrap() {
                Cause::Discharge => {
                    let Kind::Difference(_, _, site) = &self.graph.rows[i as usize].kind else {
                        unreachable!()
                    };
                    (Reason::Discharge, site, false)
                }
                Cause::Forwarded(id) => {
                    let Kind::Difference(input, _, site) = &self.graph.rows[id as usize].kind
                    else {
                        unreachable!()
                    };
                    visit(if i == id { *input } else { id });
                    (Reason::Forwarded, site, false)
                }
                Cause::Fixed => {
                    let Kind::Fixed(_, origin) = &self.graph.rows[i as usize].kind else {
                        unreachable!()
                    };
                    (Reason::Fixed, origin, false)
                }
                Cause::Equality(id) => {
                    let eq = &self.graph.constraints[id as usize];
                    visit(eq.other(i));
                    (
                        Reason::Equality,
                        &eq.origin,
                        self.graph.derivation(id as usize).is_some(),
                    )
                }
                Cause::AbsentResult(parent) => {
                    let Kind::Union(_, _, origin, _) = &self.graph.rows[parent as usize].kind
                    else {
                        unreachable!()
                    };
                    visit(parent);
                    (
                        Reason::AbsentResult,
                        origin,
                        self.graph.rows[parent as usize].derived(),
                    )
                }
                Cause::BothAbsent => {
                    let Kind::Union(a, b, origin, _) = &self.graph.rows[i as usize].kind else {
                        unreachable!()
                    };
                    visit(*b);
                    visit(*a);
                    (
                        Reason::BothAbsent,
                        origin,
                        self.graph.rows[i as usize].derived(),
                    )
                }
            };
            proof.absence.push(Step {
                derived,
                reason,
                replay,
                pin,
                origin: origin.clone(),
            });
        }
        proof
    }
}

impl RowEquality {
    fn other(&self, row: u32) -> u32 {
        if self.left.index == row {
            self.right.index
        } else {
            self.left.index
        }
    }
}

impl Transaction<'_> {
    // A positive union cycle admits arbitrary extra labels. Its least solution
    // contains exactly the non-recursive leaves reachable from each body.
    // Keep callback variables symbolic and preserve the original joins for
    // occurrence evidence. Only the provisional final arrows are substituted.
    pub(crate) fn recursive_effects(
        &mut self,
        equations: &[(Row, Row, Origin)],
        first_equality: usize,
        outer_types: usize,
        parameters: impl Iterator<Item = super::Ty>,
        empty: Row,
    ) -> Result<(), Error> {
        let base = equations.first().ok_or(Error::InvalidHandle)?.0.index;
        let count = self.row_count() - base as usize;
        self.charge(count)?;
        // A higher-order call can introduce a fresh callback row equal to
        // a recursive arrow (or a union containing one). Mark only those
        // dependencies. Other unknown leaves remain symbolic. Each pass
        // adds at least one mark or stops. All original equations remain.
        let mut rows = Vec::new();
        rows.try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        rows.resize(count, (None, 0usize, 0u32));
        let is_input = self.recursive_inputs(outer_types, first_equality, parameters)?;
        for &(latent, body, _) in equations {
            // Unifying an unconstrained parameter with a partial application
            // can share the arrow itself without recording an equality.
            // Keep that input symbolic. The final equation still constrains it.
            if !is_input(latent) {
                rows[(latent.index - base) as usize].0 = Some(body);
            }
        }
        let offset = |r: Row| r.index.checked_sub(base).map(|i| i as usize);
        let edges = self.constraints().len() - first_equality;
        if edges != 0 {
            loop {
                self.charge(count + edges)?;
                let mut changed = false;
                for i in 0..count {
                    if rows[i].0.is_some() {
                        continue;
                    }
                    let index = base as usize + i;
                    let node = &self.graph.rows[index];
                    if let Some(children) = node.dependencies() {
                        if children.iter().any(|&child| {
                            child >= base as usize && rows[child - base as usize].0.is_some()
                        }) {
                            rows[i].0 = Some(node.handle(index));
                            changed = true;
                        }
                    }
                }
                for edge in &self.constraints()[first_equality..] {
                    for (target, source) in [(edge.left, edge.right), (edge.right, edge.left)] {
                        if let (Some(t), Some(s)) = (offset(target), offset(source)) {
                            if rows[t].0.is_none()
                                && rows[s].0.is_some()
                                && !is_input(target)
                                && self.row(target)?.unknown()
                            {
                                rows[t].0 = Some(source);
                                changed = true;
                            }
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        let mut pending = Vec::new();
        for (index, (latent, body, site)) in equations.iter().enumerate() {
            let mut result = empty;
            push(&mut pending, (*body, 0u32))?;
            while let Some((row, mut mask)) = pending.pop() {
                self.charge(1)?;
                if row == empty {
                    continue;
                }
                if let Some(offset) = row.index.checked_sub(base) {
                    // A leaf contributes on every path that does not mask it.
                    // Intersect masks at joins. Each revisit must expose at
                    // least one more bit, so even cycles cost at most 33 visits.
                    let (replacement, visit, previous) = &mut rows[offset as usize];
                    if *visit == index + 1 {
                        mask &= *previous;
                        if mask == *previous {
                            continue;
                        }
                    }
                    *previous = mask;
                    *visit = index + 1;
                    if let Some(target) = replacement.filter(|&target| target != row) {
                        push(&mut pending, (target, mask))?;
                        continue;
                    }
                    if *replacement == Some(row) && self.row(row)?.unknown() {
                        continue;
                    }
                    match self.inspect(row)? {
                        RowExpr::Union(a, b, _) => {
                            push(&mut pending, (b, mask))?;
                            push(&mut pending, (a, mask))?;
                            continue;
                        }
                        RowExpr::Difference(input, handled, _) => {
                            self.step()?;
                            let bits = self.row(handled)?.constant().ok_or(Error::InvalidHandle)?;
                            push(&mut pending, (input, mask | bits))?;
                            continue;
                        }
                        _ => {}
                    }
                }
                if !self.row_is_empty(row) {
                    let row = if mask == 0 {
                        row
                    } else {
                        let handled = self.add_row(Kind::Fixed(mask, site.clone()))?;
                        self.discharge(row, handled, site.clone())?
                    };
                    result = if result == empty {
                        row
                    } else {
                        self.union(result, row, site.clone())?
                    };
                }
            }
            self.equal(*latent, result, site.clone())?;
        }
        Ok(())
    }
}
