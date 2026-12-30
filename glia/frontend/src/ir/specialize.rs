//! Shared typed compilation plan. One planner resolves ground types and
//! representations, specializes named functions and callbacks into shared Wasm
//! function bodies, assigns captures, and emits representation-neutral actions.
//! Evaluation order, effects, failure propagation and resource charging are
//! decided here once; emission only maps typed actions to machine layouts.
use super::Symbol;
use super::{
    Definition, DefinitionKind, Id, Local, Node, Op, PipeInput, Program, Step, TypeKey, ValueKind,
};
use crate::analysis::{ArithmeticOperator, OrdinaryKind, PinnedKind, ProjectionField};
use crate::types::{BindingId, Error, Origin, Row, RowExpr, Shape, Ty};
use crate::{ShortCircuitOperator, Span};
use budget::Budget;
pub use budget::Limits;
use budget::Usage;

pub(crate) use super::value::{Scalar, TypeId, TypeTable};

mod budget;
pub mod phrase;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TempId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PatternId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BodyOrigin {
    Declaration(Symbol),
    Literal(Symbol),
    Value(Symbol),
}

// Static callback parameters specialize the body but do not cross the
// Wasm signature. Forwarding a callback reuses its reserved body index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Argument {
    Value(ValueKind),
    Callback(u32),
    UnusedCallback,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Key {
    pub origin: BodyOrigin,
    pub params: Vec<Argument>,
    pub result: ValueKind,
    pub lexical_parent: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Param {
    pub binding: Option<Symbol>,
    pub kind: ValueKind,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Capture {
    pub binding: Symbol,
    pub kind: ValueKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PatternPlanKind {
    Tuple { start: u32, len: u32 },
    Constructor(crate::types::ConstructorId, Option<PatternId>),
    Bind { named: bool },
    Bool(bool),
    None,
    Some(PatternId),
    Pair(PatternId, PatternId),
    EmptyList,
    Cons(PatternId, PatternId),
}

#[derive(Clone, Debug)]
pub(crate) struct PatternPlan {
    pub source: u32,
    pub kind: PatternPlanKind,
    pub value: ValueKind,
    pub binding: Option<Symbol>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ByteAction {
    OfI32,
    ByteToI32,
    ReadOrFail,
    WriteOrFail,
    WriteStringOrFail,
}

/// Unit-payload failures selected by the checked primitive contract.
/// The command wrapper maps every uncaught alternative to ABI status 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypedFailure {
    ReadError,
    WriteError,
}

impl ByteAction {
    pub fn failure(self) -> Option<TypedFailure> {
        match self {
            Self::ReadOrFail => Some(TypedFailure::ReadError),
            Self::WriteOrFail | Self::WriteStringOrFail => Some(TypedFailure::WriteError),
            Self::OfI32 | Self::ByteToI32 => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum CallArgs {
    Stack,
    Empty,
    Temps { start: u32, len: u32 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Action<'p> {
    Value(&'p Node<'p>, ValueKind),
    I32Bit(crate::numeric::BitOp),
    Session {
        reference: &'p Node<'p>,
        call: Option<(&'p Node<'p>, bool)>,
    },
    Reference {
        binding: Symbol,
        kind: ValueKind,
    },
    Bind(Option<Symbol>, ValueKind),
    Discard(ValueKind),
    SaveLeft(&'p Node<'p>),
    Tuple(&'p Node<'p>, ValueKind),
    Constructor(
        &'p Node<'p>,
        ValueKind,
        &'p crate::types::ConstructorId,
        Option<ValueKind>,
    ),
    FinishPair(&'p Node<'p>, ValueKind),
    OptionSome(ValueKind),
    OptionNone(ValueKind),
    TempStore(TempId),
    ListBuild {
        start: u32,
        len: u32,
        tail: Option<TempId>,
        acc: TempId,
        kind: ValueKind,
    },
    PatternBind {
        node: &'p Node<'p>,
        pattern: PatternId,
        subject: TempId,
        kind: ValueKind,
    },
    MatchStart {
        node: &'p Node<'p>,
        subject: TempId,
        result: ValueKind,
    },
    MatchArmStart {
        node: &'p Node<'p>,
        arm: u32,
        pattern: PatternId,
        subject: ValueKind,
    },
    MatchArmEnd {
        node: &'p Node<'p>,
        arm: u32,
        result: ValueKind,
    },
    MatchEnd {
        node: &'p Node<'p>,
        result: ValueKind,
    },
    PairProject {
        field: ProjectionField,
        pair: ValueKind,
        result: ValueKind,
    },
    BeginRhs(&'p Step),
    Arithmetic(&'p Step),
    CompareLeft(&'p Node<'p>, ValueKind),
    Compare(&'p Node<'p>, ValueKind),
    If(IfAction<'p>),
    ShortCircuit(ShortCircuitAction<'p>),
    PipeSuspend {
        input: ValueKind,
    },
    PipeCall {
        target: usize,
        tail: bool,
        input: ValueKind,
        result: ValueKind,
    },
    Range(crate::analysis::RangeOp),
    Byte(ByteAction),
    OptionFold {
        target: usize,
        result: TempId,
        option: TempId,
        option_kind: ValueKind,
        result_kind: ValueKind,
    },
    ListMap {
        target: usize,
        cur: TempId,
        rev: TempId,
        out: TempId,
        call: TempId,
        input: ValueKind,
        result: ValueKind,
    },
    ListFold {
        target: usize,
        acc: TempId,
        cur: TempId,
        call: TempId,
        result: ValueKind,
    },
    Call {
        target: usize,
        tail: bool,
        args: CallArgs,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum BranchResult {
    Value(ValueKind),
    /// An existing function handle selected by a phrase. No command layout.
    Function,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum IfAction<'p> {
    Begin(&'p Node<'p>, BranchResult),
    Else(&'p Node<'p>, BranchResult),
    End(&'p Node<'p>, BranchResult),
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(crate) enum ShortCircuitAction<'p> {
    Begin(&'p Node<'p>),
    Value(&'p Node<'p>, bool),
    Else(&'p Node<'p>),
    End(&'p Node<'p>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unsupported(Origin),
    WorkLimit,
    StorageLimit,
    BodyLimit,
    PendingLimit,
    OperationLimit,
    CallLimit,
    Allocation,
    InconsistentAnalysis,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::WorkLimit => Self::WorkLimit,
            Error::Allocation => Self::Allocation,
            _ => Self::InconsistentAnalysis,
        }
    }
}

type Result<T> = std::result::Result<T, Failure>;

pub(crate) struct Body<'p> {
    pub params: Vec<Param>,
    pub captures: Vec<Capture>,
    pub result: ValueKind,
    pub actions: Vec<Action<'p>>,
    pub fallible: bool,
    context: u32,
    capture_head: Option<usize>,
}

pub(crate) struct Plan<'p> {
    pub types: TypeTable,
    pub patterns: Vec<PatternPlan>,
    pub pattern_fields: Vec<PatternId>,
    pub temps: Vec<ValueKind>,
    pub call_args: Vec<TempId>,
    pub init: Vec<Action<'p>>,
    pub entry: usize,
    pub bodies: Vec<Body<'p>>,
    #[allow(dead_code)]
    pub usage: Usage,
    pub needs_failure: bool,
}

impl<'p> Plan<'p> {
    pub fn build(program: &'p Program<'p>, work: &mut u32, limits: Limits) -> Result<Self> {
        Planner::new(program, work, limits).build()
    }
}

#[derive(Clone, Debug)]
struct PolyDef {
    site: ValueSite,
    binding: Symbol,
    body: Id,
    declared_ty: Ty,
}

// Ground specializations are discovered at use sites. Insert their
// initializers at the original definition, even when discovered in a callee.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ValueSite {
    caller: Option<usize>,
    at: usize,
    order: usize,
    context: u32,
}

impl Draft<'_> {
    fn value_site(&self, order: usize) -> ValueSite {
        ValueSite {
            caller: self.body,
            at: self.actions.len(),
            order,
            context: self.context,
        }
    }
}

struct Context {
    parent: Option<u32>,
    bindings: Vec<(Symbol, ValueKind)>,
    binding_index: Option<std::collections::HashMap<Symbol, usize>>,
    polies: Vec<PolyDef>,
    functions: Vec<Symbol>,
    subst: Vec<(Ty, ValueKind)>,
    wrapper: bool,
}

struct Draft<'p> {
    context: u32,
    body: Option<usize>,
    subst: Vec<(Ty, ValueKind)>,
    actions: Vec<Action<'p>>,
    captures: Vec<Capture>,
}

#[derive(Clone, Copy)]
struct ParamSpec {
    binding: Option<Symbol>,
    declared: Ty,
    actual: Argument,
}

struct Job {
    index: usize,
    params: Vec<ParamSpec>,
    declared_result: Ty,
    actual_result: ValueKind,
    owner: u32,
    body: u32,
    lexical_parent: Option<u32>,
    span: Span,
}

#[derive(Clone)]
struct Edge {
    caller: Option<usize>,
    target: usize,
    origin: Origin,
    available: usize,
    applied: usize,
    next_same_target: Option<usize>,
    queued: bool,
}

#[derive(Clone, Copy)]
enum ActionCause {
    Direct,
    Target(usize),
    None,
}

fn action_cause(action: &Action<'_>) -> ActionCause {
    match action {
        Action::Byte(op) if op.failure().is_some() => ActionCause::Direct,
        Action::Call { target, .. }
        | Action::PipeCall { target, .. }
        | Action::OptionFold { target, .. }
        | Action::ListMap { target, .. }
        | Action::ListFold { target, .. } => ActionCause::Target(*target),
        _ => ActionCause::None,
    }
}

#[derive(Clone)]
struct ClosedCheck {
    target: usize,
    origin: Origin,
}

#[derive(Clone, Copy)]
enum Task<'p> {
    // Only the expression whose value is returned inherits tail position.
    // In particular, argument evaluation and initializers never inherit it.
    Eval(Id, bool),
    Emit(Action<'p>),
    Apply(&'p Node<'p>, Callable, CallArgs, bool),
    BindDef(&'p Definition, ValueKind),
    Step(&'p [Step]),
    Combine(&'p Step),
    PipeStage(Id, usize, bool),
    PipeConstruct(Id),
    PipeInvoke(Id, usize, bool),
}

struct Planner<'p, 'w> {
    root: &'p Program<'p>,
    program: &'p Program<'p>,
    budget: Budget<'w>,
    types: TypeTable,
    patterns: Vec<PatternPlan>,
    pattern_fields: Vec<PatternId>,
    temps: Vec<ValueKind>,
    bodies: Vec<Body<'p>>,
    body_cache: std::collections::HashMap<Key, usize>,
    callbacks: std::collections::HashMap<(u32, Symbol), usize>,
    definition_map: std::collections::HashMap<Symbol, usize>,
    contexts: Vec<Context>,
    call_args: Vec<TempId>,
    root_polies: Vec<PolyDef>,
    specializations: Vec<(ValueSite, usize)>,
    value_order: usize,
    jobs: Vec<Option<Job>>,
    next_job: usize,
    edges: Vec<Edge>,
    closed_checks: Vec<ClosedCheck>,
    tasks: Vec<Task<'p>>,
    active_tasks: usize,
    unify_pending: Vec<(Ty, ValueKind)>,
    type_tasks: Vec<TypeTask>,
    type_results: Vec<TypeId>,
    type_vars: Vec<Ty>,
    action_count: usize,
}

include!("specialize_impl.rs");
include!("specialize_impl2.rs");
include!("specialize_impl3.rs");
