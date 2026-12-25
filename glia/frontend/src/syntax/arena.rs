//! Append-only storage for one parse. IDs identify syntax occurrences within
//! these tables. Later passes must assign separate identities to bindings.
use super::{Binder, Comparison, Name, Operator, Parameter, ShortCircuitOperator, Span, Spanned};
use crate::Failure;

#[derive(Clone, Copy, Debug)]
pub(crate) struct DefId(usize);
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExprId(pub(super) usize);
#[derive(Clone, Copy, Debug)]
pub(crate) struct NameId(usize);
#[derive(Clone, Copy, Debug)]
pub(crate) struct PatId(pub(super) usize);

#[derive(Debug)]
pub(crate) enum Pat {
    EmptyList,
    Cons(PatId, PatId),
    Bind(Binder),
    Pair(PatId, PatId),
    None,
    Some(PatId),
    Bool(bool),
}

#[derive(Debug)]
pub(crate) enum Root {
    Definition(DefId),
    Expression(ExprId),
}

#[derive(Debug)]
pub(crate) struct Def {
    pub span: Span,
    pub binder: Binder,
    pub parameters: Vec<Parameter>,
    pub pure: Option<Span>,
    pub body: ExprId,
}

#[derive(Debug)]
pub(crate) struct MapField {
    pub key: Span,
    pub text: String,
    pub value: ExprId,
}

#[derive(Debug)]
pub(crate) enum Node {
    Map(Vec<MapField>),
    // When true, the last expression supplies the list tail.
    List(Vec<ExprId>, bool),
    OptionNone,
    OptionSome(ExprId),
    Match(ExprId, Vec<(PatId, ExprId)>),
    Destructure(PatId, ExprId, ExprId),
    Name(NameId),
    Integer(i32),
    Bool(bool),
    Compare(ExprId, Comparison, usize, ExprId),
    ShortCircuit(ExprId, ShortCircuitOperator, Span, ExprId),
    If(ExprId, ExprId, ExprId),
    String(String),
    Unit,
    Group(ExprId),
    Pair(ExprId, ExprId),
    Let(DefId, ExprId),
    Func(Vec<Parameter>, ExprId),
    Perform(NameId, ExprId),
    Apply(ExprId, Vec<ExprId>),
    Negate(Vec<Span>, ExprId),
    Infix(ExprId, Vec<(Spanned<Operator>, ExprId)>),
    Pipe(ExprId, Vec<(Span, ExprId)>),
}

// A name and a pattern each consume a distinct token and fit in the
// existing name slot. Sharing storage keeps a parsed shell submission
// inline without adding a fourth Vec. Only patterns need checker facts.
#[derive(Debug)]
enum Auxiliary {
    Name(Name),
    Pattern(Spanned<Pat>, u32),
}

// Only the tables own nodes. Abandoning a partial parse drops the same flat
// buffers as dropping a finished file, even for nodes without a root yet.
#[derive(Debug, Default)]
pub(crate) struct Arena {
    definitions: Vec<Def>,
    // Include local declarations, even those checked after an earlier RHS.
    pub(crate) has_pure: bool,
    pub(super) expressions: Vec<Spanned<Node>>,
    auxiliary: Vec<Auxiliary>,
    pub(crate) pattern_count: u32,
}

impl Arena {
    pub(super) fn definition_ids(
        &self,
    ) -> impl ExactSizeIterator<Item = DefId> + DoubleEndedIterator {
        (0..self.definitions.len()).map(DefId)
    }

    pub(crate) fn definition_at(&self, index: usize) -> Option<super::Definition<'_>> {
        (index < self.definitions.len()).then(|| self.definition(DefId(index)))
    }

    pub(crate) fn define(&mut self, def: Def) -> Result<DefId, Failure> {
        self.definitions
            .try_reserve(1)
            .map_err(|_| Failure::Allocation(def.span.start))?;
        let id = DefId(self.definitions.len());
        self.has_pure |= def.pure.is_some();
        self.definitions.push(def);
        Ok(id)
    }

    pub(crate) fn push(&mut self, span: Span, value: Node) -> Result<ExprId, Failure> {
        self.expressions
            .try_reserve(1)
            .map_err(|_| Failure::Allocation(span.start))?;
        let id = ExprId(self.expressions.len());
        self.expressions.push(Spanned { span, value });
        Ok(id)
    }

    pub(super) fn pattern_at(&self, id: PatId) -> (&Spanned<Pat>, usize) {
        let Auxiliary::Pattern(p, index) = &self.auxiliary[id.0] else {
            unreachable!()
        };
        (p, *index as usize)
    }

    pub(crate) fn list_pattern(
        &mut self,
        span: Span,
        heads: Vec<PatId>,
        tail: Option<PatId>,
    ) -> Result<PatId, Failure> {
        // Expand only syntax. The suffix nodes use their actual source
        // ranges. The closing bracket denotes an implicit empty tail.
        let mut rest = match tail {
            Some(id) => id,
            None => self.pattern(span.end - 1..span.end, Pat::EmptyList)?,
        };
        for (i, head) in heads.into_iter().enumerate().rev() {
            let start = if i == 0 {
                span.start
            } else {
                self.pattern_at(head).0.span.start
            };
            rest = self.pattern(start..span.end, Pat::Cons(head, rest))?;
        }
        Ok(rest)
    }

    pub(crate) fn pattern(&mut self, span: Span, value: Pat) -> Result<PatId, Failure> {
        self.auxiliary
            .try_reserve(1)
            .map_err(|_| Failure::Allocation(span.start))?;
        let id = PatId(self.auxiliary.len());
        self.auxiliary.push(Auxiliary::Pattern(
            Spanned { span, value },
            self.pattern_count,
        ));
        // At most one pattern per source token.
        const {
            assert!(crate::TOKEN_BUDGET < u32::MAX as usize);
        }
        self.pattern_count += 1;
        Ok(id)
    }

    pub(crate) fn name(&mut self, name: Name) -> Result<NameId, Failure> {
        self.auxiliary
            .try_reserve(1)
            .map_err(|_| Failure::Allocation(name.member.span.start))?;
        let id = NameId(self.auxiliary.len());
        self.auxiliary.push(Auxiliary::Name(name));
        Ok(id)
    }
}

impl std::ops::Index<DefId> for Arena {
    type Output = Def;
    fn index(&self, id: DefId) -> &Def {
        &self.definitions[id.0]
    }
}

impl std::ops::Index<ExprId> for Arena {
    type Output = Spanned<Node>;
    fn index(&self, id: ExprId) -> &Self::Output {
        &self.expressions[id.0]
    }
}

impl std::ops::Index<NameId> for Arena {
    type Output = Name;
    fn index(&self, id: NameId) -> &Name {
        let Auxiliary::Name(name) = &self.auxiliary[id.0] else {
            unreachable!()
        };
        name
    }
}
