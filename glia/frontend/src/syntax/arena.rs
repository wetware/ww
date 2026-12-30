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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GroupId(pub(super) usize);

#[derive(Debug)]
pub(crate) enum Pat {
    EmptyList,
    Cons(PatId, PatId),
    Bind(Binder),
    Pair(PatId, PatId),
    Tuple(Vec<PatId>),
    Constructor(NameId, Option<PatId>),
    None,
    Some(PatId),
    Bool(bool),
}

#[derive(Debug)]
pub(crate) enum Root {
    Types,
    Definition(DefId),
    Group(GroupId),
    Expression(ExprId),
}

#[derive(Debug)]
pub(crate) struct Def {
    pub public: bool,
    pub span: Span,
    pub binder: Binder,
    pub parameters: Vec<Parameter>,
    pub pure: Option<Span>,
    pub body: ExprId,
    pub recursive: bool,
}

#[derive(Debug)]
pub(crate) struct Group {
    pub first: DefId,
    pub rest: Vec<DefId>,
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
    Magnitude {
        negative: bool,
        magnitude: Option<u64>,
    },
    Bool(bool),
    Compare(ExprId, Comparison, usize, ExprId),
    ShortCircuit(ExprId, ShortCircuitOperator, Span, ExprId),
    If(ExprId, ExprId, ExprId),
    String(String),
    Bytes(Vec<u8>),
    Unit,
    Group(ExprId),
    Pair(ExprId, ExprId),
    Tuple(Vec<ExprId>),
    Let(DefId, ExprId),
    UpperLet(DefId, PatId, ExprId),
    LetGroup(GroupId, ExprId),
    Func(Vec<Parameter>, ExprId),
    Perform(NameId, ExprId),
    Apply(ExprId, Vec<ExprId>),
    Negate(Vec<Span>, ExprId),
    Infix(ExprId, Vec<(Spanned<Operator>, ExprId)>),
    Pipe(ExprId, Vec<(Span, ExprId)>),
}

// Names, patterns and groups share storage. Only patterns need checker facts.
#[derive(Debug)]
enum Auxiliary {
    Group(Group),
    Name(Name),
    Pattern(Spanned<Pat>, u32),
}

// Only the tables own nodes. Abandoning a partial parse drops the same flat
// buffers as dropping a finished file, even for nodes without a root yet.
#[derive(Debug, Default)]
pub(crate) struct Arena {
    definitions: Vec<Def>,
    pub(crate) types: Vec<super::TypeSyntax>,
    pub(crate) terms: Vec<Spanned<super::TypeExprKind>>,
    // Include local declarations, even those checked after an earlier RHS.
    pub(crate) has_pure: bool,
    // Check parsing retains out-of-i32 decimals and direct negative zero.
    pub(crate) contextual: bool,
    pub(super) expressions: Vec<Spanned<Node>>,
    auxiliary: Vec<Auxiliary>,
    pub(crate) pattern_count: u32,
}

impl Arena {
    // Only an ungrouped Some used as an argument can change application
    // precedence when the bootstrap constructor is shadowed.
    pub(crate) fn ambiguous_some(&self) -> bool {
        let some = |id: &ExprId| matches!(self[*id].value, Node::OptionSome(_));
        self.expressions.iter().any(|e| match &e.value {
            Node::Apply(_, args) => args.iter().any(some),
            Node::Perform(_, arg) | Node::OptionSome(arg) => some(arg),
            _ => false,
        })
    }

    pub(super) fn definition_ids(
        &self,
    ) -> impl ExactSizeIterator<Item = DefId> + DoubleEndedIterator {
        (0..self.definitions.len()).map(DefId)
    }

    pub(crate) fn definition_at(&self, index: usize) -> Option<super::Definition<'_>> {
        (index < self.definitions.len()).then(|| self.definition(DefId(index)))
    }

    pub(crate) fn group(
        &mut self,
        start: usize,
        first: DefId,
        recursive: bool,
    ) -> Result<GroupId, Failure> {
        self.definitions[first.0].span.start = start;
        self.definitions[first.0].recursive = recursive;
        self.auxiliary
            .try_reserve(1)
            .map_err(|_| Failure::Allocation(self[first].span.start))?;
        let id = GroupId(self.auxiliary.len());
        self.auxiliary.push(Auxiliary::Group(Group {
            first,
            rest: Vec::new(),
        }));
        Ok(id)
    }

    pub(crate) fn extend_group(
        &mut self,
        id: GroupId,
        start: usize,
        member: DefId,
    ) -> Result<(), Failure> {
        self.definitions[member.0].span.start = start;
        self.definitions[member.0].recursive = true;
        let Auxiliary::Group(group) = &mut self.auxiliary[id.0] else {
            unreachable!()
        };
        group
            .rest
            .try_reserve(1)
            .map_err(|_| Failure::Allocation(start))?;
        group.rest.push(member);
        Ok(())
    }

    pub(crate) fn group_len(&self, id: GroupId) -> usize {
        1 + self[id].rest.len()
    }

    pub(crate) fn group_definitions(
        &self,
        id: GroupId,
    ) -> impl ExactSizeIterator<Item = DefId> + DoubleEndedIterator + '_ {
        let group = &self[id];
        (0..1 + group.rest.len()).map(move |i| {
            if i == 0 {
                group.first
            } else {
                group.rest[i - 1]
            }
        })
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

    pub(super) fn is_pattern(&self, index: usize) -> bool {
        matches!(self.auxiliary[index], Auxiliary::Pattern(..))
    }

    pub(crate) fn publish(&mut self, id: GroupId, start: usize) -> GroupId {
        let Auxiliary::Group(group) = &self.auxiliary[id.0] else {
            unreachable!()
        };
        self.definitions[group.first.0].span.start = start;
        self.definitions[group.first.0].public = true;
        for member in &group.rest {
            self.definitions[member.0].public = true;
        }
        id
    }

    pub(super) fn pattern_at(&self, id: PatId) -> (&Spanned<Pat>, usize) {
        let Auxiliary::Pattern(p, index) = &self.auxiliary[id.0] else {
            unreachable!()
        };
        (p, *index as usize)
    }

    pub(crate) fn constructor_pattern(
        &mut self,
        span: Span,
        id: NameId,
        payload: Option<PatId>,
    ) -> Result<PatId, Failure> {
        let name = &self[id];
        let pat = match (name.module.as_ref(), name.member.value.as_str(), payload) {
            (None, "None", None) => Pat::None,
            (None, "Some", Some(x)) => Pat::Some(x),
            _ => Pat::Constructor(id, payload),
        };
        self.pattern(span, pat)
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

impl std::ops::Index<GroupId> for Arena {
    type Output = Group;
    fn index(&self, id: GroupId) -> &Group {
        let Auxiliary::Group(group) = &self.auxiliary[id.0] else {
            unreachable!()
        };
        group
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
