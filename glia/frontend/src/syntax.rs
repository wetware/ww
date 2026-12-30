pub(crate) mod arena;
use arena::*;

pub use glia_lex::{Span, Spanned};

pub type Identifier = Spanned<String>;

#[derive(Debug, PartialEq, Eq)]
pub struct Name {
    pub module: Option<Identifier>,
    pub member: Identifier,
}

/// A single, unresolved variant family. The checker resolves all headers
/// before inspecting any constructor payloads.
#[derive(Debug, PartialEq, Eq)]
pub struct TypeSyntax {
    pub span: Span,
    pub name: Identifier,
    pub visibility: crate::types::TypeVisibility,
    /// Span of the contextual `eq` in an opaque author's opt-in.
    pub opaque_equality: Option<Span>,
    pub parameters: Vec<Identifier>,
    pub constructors: Vec<ConstructorSyntax>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ConstructorSyntax {
    pub span: Span,
    pub name: Identifier,
    pub payload: Option<TypeExpr>,
}

/// Complete payload type in postorder. The last node is the root.
/// A flat table keeps parsing and destruction independent of nesting depth.
#[derive(Debug, PartialEq, Eq)]
pub struct TypeExpr {
    pub span: Span,
    pub nodes: Vec<Spanned<TypeExprKind>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TypeExprKind {
    Unit,
    Variable(Identifier),
    /// Name and number of immediate type arguments.
    Named(Name, usize),
    /// Number of fields. Pairs have arity two.
    Tuple(usize),
    /// Exactly two children, argument followed by result.
    Arrow,
}

/// None denotes the discard binder.
pub type Binder = Spanned<Option<String>>;

#[derive(Debug, PartialEq, Eq)]
pub enum Parameter {
    Bind(Binder),
    Unit(Span),
}

/// Owns the syntax of a complete file, including local definitions.
#[derive(Debug)]
pub struct File {
    pub(crate) arena: Arena,
    pub(crate) roots: Vec<DefId>,
    pub(crate) groups: Vec<GroupId>,
}

impl File {
    pub fn types(&self) -> &[TypeSyntax] {
        &self.arena.types
    }

    pub(crate) fn expression_count(&self) -> usize {
        self.arena.expressions.len()
    }

    /// Visit every occurrence in index order without a traversal stack.
    pub(crate) fn expressions(&self) -> impl ExactSizeIterator<Item = Expr<'_>> {
        (0..self.expression_count()).map(|i| self.arena.expr(ExprId(i)))
    }

    pub(crate) fn owns(&self, expr: Expr<'_>) -> bool {
        std::ptr::eq(expr.arena, &self.arena)
    }

    /// Top-level definitions in source order.
    pub fn definitions(
        &self,
    ) -> impl ExactSizeIterator<Item = Definition<'_>> + DoubleEndedIterator {
        self.roots.iter().map(|&id| self.arena.definition(id))
    }

    /// Top-level definition groups in source order.
    pub fn groups(
        &self,
    ) -> impl ExactSizeIterator<Item = DefinitionGroup<'_>> + DoubleEndedIterator {
        self.groups.iter().map(|&id| DefinitionGroup {
            arena: &self.arena,
            id,
        })
    }
}

/// Owns the syntax of one phrase independently of the source string.
/// Keep this owner alive while inspecting the borrowed root.
///
/// ```compile_fail,E0597
/// let root = {
///     let parsed = glia_frontend::parse_phrase("x").unwrap();
///     parsed.root()
/// };
/// drop(root);
/// ```
#[derive(Debug)]
pub struct ParsedPhrase {
    // Zero or one alternative. An ambiguous argument can refer to either
    // the bootstrap Some atom or an ordinary constructor from a prior phrase.
    pub(crate) ordinary: Vec<ParsedPhrase>,
    arena: Box<[Arena; 1]>,
    root: Root,
}

impl ParsedPhrase {
    pub(crate) fn new(arena: Arena, root: Root) -> Result<Self, crate::Failure> {
        // Keep the arena out of the submission returned on a refused ticket.
        // Reserve fallibly on stable Rust before moving the arena into the box.
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| crate::Failure::Allocation(0))?;
        storage.push(arena);
        Ok(Self {
            arena: storage.try_into().expect("exactly one phrase arena"),
            root,
            ordinary: Vec::new(),
        })
    }

    pub(crate) fn arena(&self) -> &Arena {
        &self.arena[0]
    }

    pub fn types(&self) -> &[TypeSyntax] {
        &self.arena().types
    }

    pub(crate) fn expression_count(&self) -> usize {
        self.arena().expressions.len()
    }

    pub(crate) fn owns(&self, expr: Expr<'_>) -> bool {
        std::ptr::eq(expr.arena, self.arena())
    }

    pub fn root(&self) -> Phrase<'_> {
        match self.root {
            Root::Types => Phrase::Types(self.types()),
            Root::Definition(id) => Phrase::Definition(self.arena().definition(id)),
            Root::Group(id) => Phrase::Group(DefinitionGroup {
                arena: self.arena(),
                id,
            }),
            Root::Expression(id) => Phrase::Expression(self.arena().expr(id)),
        }
    }
}

pub enum Phrase<'a> {
    Types(&'a [TypeSyntax]),
    Definition(Definition<'a>),
    Group(DefinitionGroup<'a>),
    Expression(Expr<'a>),
}

pub struct Definition<'a> {
    pub public: bool,
    pub span: Span,
    pub binder: &'a Binder,
    pub parameters: &'a [Parameter],
    pub pure: Option<Span>,
    pub body: Expr<'a>,
    pub recursive: bool,
}

/// One top-level definition or an explicit `let rec ... and ...` group.
#[derive(Clone, Copy)]
pub struct DefinitionGroup<'a> {
    arena: &'a Arena,
    id: GroupId,
}

impl<'a> DefinitionGroup<'a> {
    pub fn len(self) -> usize {
        self.arena.group_len(self.id)
    }

    pub fn is_empty(self) -> bool {
        false
    }

    pub fn recursive(self) -> bool {
        self.arena[self.arena[self.id].first].recursive
    }

    pub fn span(self) -> Span {
        let first = self.arena[self.id].first;
        let last = self
            .arena
            .group_definitions(self.id)
            .last()
            .expect("group is nonempty");
        self.arena[first].span.start..self.arena[last].span.end
    }

    pub fn definitions(
        self,
    ) -> impl ExactSizeIterator<Item = Definition<'a>> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        arena
            .group_definitions(self.id)
            .map(move |id| arena.definition(id))
    }
}

impl Arena {
    fn definition(&self, id: DefId) -> Definition<'_> {
        let def = &self[id];
        Definition {
            span: def.span.clone(),
            public: def.public,
            binder: &def.binder,
            parameters: &def.parameters,
            pure: def.pure.clone(),
            body: self.expr(def.body),
            recursive: def.recursive,
        }
    }

    fn expr(&self, id: ExprId) -> Expr<'_> {
        Expr { arena: self, id }
    }
}

/// A handle borrows its own arena. Callers never supply a table or raw index.
#[derive(Clone, Copy)]
pub struct Expr<'a> {
    arena: &'a Arena,
    id: ExprId,
}

impl<'a> Expr<'a> {
    /// A capitalized local binder with zero or one argument can also
    /// denote a constructor pattern. The checker resolves the ambiguity.
    pub fn let_pattern(self) -> Option<Pattern<'a>> {
        match self.arena[self.id].value {
            Node::UpperLet(_, id, _) => Some(Pattern {
                arena: self.arena,
                id,
            }),
            _ => None,
        }
    }

    pub(crate) fn index(self) -> usize {
        self.id.0
    }

    pub fn span(self) -> Span {
        self.arena[self.id].span.clone()
    }

    pub(crate) fn arena_expressions(
        self,
    ) -> impl ExactSizeIterator<Item = Expr<'a>> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        (0..arena.expressions.len()).map(move |index| Expr {
            arena,
            id: ExprId(index),
        })
    }

    pub(crate) fn arena_expr(self, index: usize) -> Option<Expr<'a>> {
        self.arena.expressions.get(index)?;
        Some(Expr {
            arena: self.arena,
            id: ExprId(index),
        })
    }

    pub(crate) fn arena_definitions(
        self,
    ) -> impl ExactSizeIterator<Item = Definition<'a>> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        arena.definition_ids().map(|id| arena.definition(id))
    }

    pub(crate) fn arena_definition(self, index: usize) -> Option<Definition<'a>> {
        self.arena.definition_at(index)
    }

    /// Inspect one level without allocating or descending into children.
    pub fn kind(self) -> Expression<'a> {
        use Expression::*;
        let arena = self.arena;
        match &arena[self.id].value {
            Node::Map(entries) => Map(MapEntries {
                arena,
                entries: entries.as_slice(),
            }),
            Node::List(items, spread) => {
                let (args, tail) = if *spread {
                    let (&last, prefix) = items.split_last().unwrap();
                    (prefix, Some(arena.expr(last)))
                } else {
                    (items.as_slice(), None)
                };
                List(Arguments { arena, args }, tail)
            }
            Node::OptionNone => OptionNone,
            Node::OptionSome(child) => OptionSome(arena.expr(*child)),
            Node::Match(value, arms) => Match(arena.expr(*value), Arms { arena, arms }),
            Node::Destructure(p, value, body) => Destructure(
                Pattern { arena, id: *p },
                arena.expr(*value),
                arena.expr(*body),
            ),
            Node::Name(n) => Name(&arena[*n]),
            Node::Integer(i) => Integer(*i),
            Node::Magnitude {
                negative,
                magnitude,
            } => Magnitude {
                negative: *negative,
                magnitude: *magnitude,
            },
            Node::Bool(value) => Bool(*value),
            Node::Compare(l, op, start, r) => Compare(
                arena.expr(*l),
                Spanned {
                    span: *start..*start + op.spelling().len(),
                    value: *op,
                },
                arena.expr(*r),
            ),
            Node::ShortCircuit(l, op, span, r) => ShortCircuit(
                arena.expr(*l),
                Spanned {
                    span: span.clone(),
                    value: *op,
                },
                arena.expr(*r),
            ),
            Node::If(c, t, f) => If(arena.expr(*c), arena.expr(*t), arena.expr(*f)),
            Node::String(s) => String(s),
            Node::Bytes(s) => Bytes(s),
            Node::Unit => Unit,
            Node::Group(e) => Group(arena.expr(*e)),
            Node::Tuple(args) => Tuple(Arguments { arena, args }),
            Node::Pair(l, r) => Pair(arena.expr(*l), arena.expr(*r)),
            Node::Let(d, e) | Node::UpperLet(d, _, e) => Let(arena.definition(*d), arena.expr(*e)),
            Node::LetGroup(g, e) => LetGroup(DefinitionGroup { arena, id: *g }, arena.expr(*e)),
            Node::Func(params, e) => Func(params, arena.expr(*e)),
            Node::Perform(n, e) => Perform(&arena[*n], arena.expr(*e)),
            Node::Apply(f, args) => Apply(arena.expr(*f), Arguments { arena, args }),
            Node::Negate(signs, e) => Negate(signs, arena.expr(*e)),
            Node::Infix(first, rest) => Infix(arena.expr(*first), Terms { arena, rest }),
            Node::Pipe(first, links) => Pipe(arena.expr(*first), PipeStages { arena, links }),
        }
    }
}

pub enum Expression<'a> {
    /// Ordered key/value entries. Duplicate-key policy is not specified here.
    Map(MapEntries<'a>),
    /// Explicit elements in evaluation order and optional final spread.
    List(Arguments<'a>, Option<Expr<'a>>),
    OptionNone,
    OptionSome(Expr<'a>),
    Match(Expr<'a>, Arms<'a>),
    Destructure(Pattern<'a>, Expr<'a>, Expr<'a>),
    Name(&'a Name),
    Integer(i32),
    /// Exact signed integer outside the i32 range, or direct negative zero.
    /// `magnitude` is None when the digits exceed u64. The span includes the
    /// sign, radix prefix and all digits and separators.
    Magnitude {
        negative: bool,
        magnitude: Option<u64>,
    },
    Bool(bool),
    Compare(Expr<'a>, Spanned<Comparison>, Expr<'a>),
    /// Short-circuit Boolean operator. Evaluate left once; evaluate right only
    /// when left does not determine the result.
    ShortCircuit(Expr<'a>, Spanned<ShortCircuitOperator>, Expr<'a>),
    /// Condition, true arm, false arm. Only the selected arm runs.
    If(Expr<'a>, Expr<'a>, Expr<'a>),
    /// Decoded UTF-8 content. The expression span includes both quotes.
    String(&'a str),
    Bytes(&'a [u8]),
    Unit,
    Group(Expr<'a>),
    Pair(Expr<'a>, Expr<'a>),
    Tuple(Arguments<'a>),
    Let(Definition<'a>, Expr<'a>),
    LetGroup(DefinitionGroup<'a>, Expr<'a>),
    Func(&'a [Parameter], Expr<'a>),
    Perform(&'a Name, Expr<'a>),
    /// Apply one argument at a time in source order.
    Apply(Expr<'a>, Arguments<'a>),
    /// Prefix signs in source order, applied from right to left.
    Negate(&'a [Span], Expr<'a>),
    /// Left fold at one precedence level.
    Infix(Expr<'a>, Terms<'a>),
    /// Left-associative input-first forward stages. The first expression
    /// supplies the initial input; each later expression is a transformation.
    Pipe(Expr<'a>, PipeStages<'a>),
}

#[derive(Clone, Copy)]
pub struct PipeStages<'a> {
    arena: &'a Arena,
    links: &'a [(Span, ExprId)],
}

impl<'a> PipeStages<'a> {
    pub(crate) fn get(&self, index: usize) -> Option<(Span, Expr<'a>)> {
        self.links
            .get(index)
            .map(|(pipe, id)| (pipe.clone(), self.arena.expr(*id)))
    }

    pub fn len(&self) -> usize {
        self.links.len()
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (Span, Expr<'a>)> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        self.links
            .iter()
            .map(move |(pipe, id)| (pipe.clone(), arena.expr(*id)))
    }
}

#[derive(Clone, Copy)]
pub struct MapEntries<'a> {
    arena: &'a Arena,
    entries: &'a [MapField],
}

#[derive(Clone)]
pub struct MapEntry<'a> {
    /// Span of the key expression, including any grouping or delimiters.
    pub key: Span,
    pub key_expr: Expr<'a>,
    /// Decoded key bytes without normalization when the key is a string literal.
    pub key_text: Option<&'a str>,
    pub value: Expr<'a>,
}

fn map_entry<'a>(arena: &'a Arena, field: &'a MapField) -> MapEntry<'a> {
    let key_expr = arena.expr(field.key);
    let key_text = match &arena[field.key].value {
        Node::String(text) => Some(text.as_str()),
        _ => None,
    };
    MapEntry {
        key: key_expr.span(),
        key_expr,
        key_text,
        value: arena.expr(field.value),
    }
}

impl<'a> MapEntries<'a> {
    pub fn get(&self, index: usize) -> Option<MapEntry<'a>> {
        self.entries
            .get(index)
            .map(|field| map_entry(self.arena, field))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = MapEntry<'a>> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        self.entries
            .iter()
            .map(move |field| map_entry(arena, field))
    }
}

#[derive(Clone, Copy)]
pub struct Pattern<'a> {
    pub(crate) arena: &'a Arena,
    id: PatId,
}

pub enum PatternKind<'a> {
    EmptyList,
    Cons(Pattern<'a>, Pattern<'a>),
    Bind(&'a Binder),
    Pair(Pattern<'a>, Pattern<'a>),
    Tuple(Patterns<'a>),
    Constructor(&'a Name, Option<Pattern<'a>>),
    None,
    Some(Pattern<'a>),
    Bool(bool),
}

impl<'a> Pattern<'a> {
    pub(crate) fn index(self) -> usize {
        self.arena.pattern_at(self.id).1
    }
    pub fn span(self) -> Span {
        self.arena.pattern_at(self.id).0.span.clone()
    }

    pub fn kind(self) -> PatternKind<'a> {
        let child = |id| Self {
            arena: self.arena,
            id,
        };
        match &self.arena.pattern_at(self.id).0.value {
            Pat::Bind(b) => PatternKind::Bind(b),
            Pat::Tuple(items) => PatternKind::Tuple(Patterns {
                arena: self.arena,
                items,
            }),
            Pat::Constructor(name, payload) => {
                PatternKind::Constructor(&self.arena[*name], payload.map(child))
            }
            Pat::Pair(x, y) => PatternKind::Pair(child(*x), child(*y)),
            Pat::Some(x) => PatternKind::Some(child(*x)),
            Pat::EmptyList => PatternKind::EmptyList,
            Pat::Cons(head, tail) => PatternKind::Cons(child(*head), child(*tail)),
            Pat::None => PatternKind::None,
            Pat::Bool(v) => PatternKind::Bool(*v),
        }
    }

    // Qualified constructors share the auxiliary table with patterns.
    // Skip names when traversing the contiguous syntax interval.
    pub(crate) fn postorder_from(self, first: Self) -> impl Iterator<Item = Self> {
        (first.id.0..=self.id.0)
            .filter(move |&i| self.arena.is_pattern(i))
            .map(move |i| Self {
                arena: self.arena,
                id: PatId(i),
            })
    }
}

#[derive(Clone, Copy)]
pub struct Patterns<'a> {
    arena: &'a Arena,
    items: &'a [PatId],
}

impl<'a> Patterns<'a> {
    pub fn get(&self, index: usize) -> Option<Pattern<'a>> {
        self.items.get(index).map(|&id| Pattern {
            arena: self.arena,
            id,
        })
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = Pattern<'a>> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        self.items.iter().map(move |&id| Pattern { arena, id })
    }
}

pub struct Arms<'a> {
    arena: &'a Arena,
    arms: &'a [(PatId, ExprId)],
}

impl<'a> Arms<'a> {
    pub(crate) fn get(&self, index: usize) -> Option<(Pattern<'a>, Expr<'a>)> {
        self.arms.get(index).map(|&(id, e)| {
            (
                Pattern {
                    arena: self.arena,
                    id,
                },
                self.arena.expr(e),
            )
        })
    }
    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (Pattern<'a>, Expr<'a>)> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        self.arms
            .iter()
            .map(move |&(id, e)| (Pattern { arena, id }, arena.expr(e)))
    }
}

#[derive(Clone, Copy)]
pub struct Arguments<'a> {
    arena: &'a Arena,
    args: &'a [ExprId],
}

impl<'a> Arguments<'a> {
    pub(crate) fn get(&self, index: usize) -> Option<Expr<'a>> {
        self.args.get(index).map(|&id| self.arena.expr(id))
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = Expr<'a>> + DoubleEndedIterator + 'a {
        let arena = self.arena;
        self.args.iter().map(move |&id| arena.expr(id))
    }
}

pub struct Terms<'a> {
    arena: &'a Arena,
    rest: &'a [(Spanned<Operator>, ExprId)],
}

impl<'a> Terms<'a> {
    pub(crate) fn get(&self, index: usize) -> Option<(&'a Spanned<Operator>, Expr<'a>)> {
        self.rest
            .get(index)
            .map(|(op, id)| (op, self.arena.expr(*id)))
    }

    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (&'a Spanned<Operator>, Expr<'a>)> + DoubleEndedIterator + 'a
    {
        let arena = self.arena;
        self.rest.iter().map(move |(op, id)| (op, arena.expr(*id)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

impl Comparison {
    pub(crate) fn is_equality(self) -> bool {
        matches!(self, Self::Equal | Self::NotEqual)
    }

    pub fn spelling(self) -> &'static str {
        match self {
            Self::Equal => "==",
            Self::NotEqual => "!=",
            Self::Less => "<",
            Self::LessEqual => "<=",
            Self::Greater => ">",
            Self::GreaterEqual => ">=",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortCircuitOperator {
    And,
    Or,
}

impl ShortCircuitOperator {
    pub fn spelling(self) -> &'static str {
        match self {
            Self::And => "&&",
            Self::Or => "||",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Add,
    Subtract,
    Multiply,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Operation {
    pub span: Span,
    pub name: Name,
    pub input: Type,
    pub output: Type,
    pub effects: Spanned<Vec<Effect>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Type {
    pub option: Option<Span>,
    pub name: Identifier,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Effect {
    pub span: Span,
    pub name: Identifier,
    pub argument: Option<Identifier>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Build nested "let x = <previous> in x" directly, beyond the parser guard.
    fn nested(arena: &mut Arena, depth: usize) -> Result<ExprId, crate::Failure> {
        let center = depth * "let x = ".len();
        let mut body = arena.push(center..center + 2, Node::Unit)?;
        for i in 1..=depth {
            let start = center - i * "let x = ".len();
            let end = center + 2 + i * " in x".len();
            let def = arena.define(Def {
                public: false,
                span: start..arena[body].span.end,
                binder: Binder {
                    span: start + 4..start + 5,
                    value: Some("x".into()),
                },
                parameters: vec![],
                pure: None,
                body,
                recursive: false,
            })?;
            let name = arena.name(Name {
                module: None,
                member: Identifier {
                    span: end - 1..end,
                    value: "x".into(),
                },
            })?;
            let use_site = arena.push(end - 1..end, Node::Name(name))?;
            body = arena.push(start..end, Node::Let(def, use_site))?;
        }
        Ok(body)
    }

    #[test]
    fn phrase_arena_reservation_reports_failure_and_retries() {
        use crate::faults::TRIAL;

        let mut arena = Arena::default();
        let root = Root::Expression(nested(&mut arena, 1).unwrap());
        TRIAL.set(Some((0, 1)));
        let refused = ParsedPhrase::new(arena, root);
        TRIAL.take();
        assert!(matches!(refused, Err(crate::Failure::Allocation(0))));
        let retry = crate::parse_phrase("let x = () in x").unwrap();
        assert!(matches!(retry.root(), Phrase::Expression(_)));
    }

    #[test]
    fn deep_traversal_and_drop_on_a_small_stack() {
        const DEPTH: usize = 20_000;
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(|| {
                let mut arena = Arena::default();
                let root = Root::Expression(nested(&mut arena, DEPTH).unwrap());
                let phrase = ParsedPhrase::new(arena, root).unwrap();
                let Phrase::Expression(mut expr) = phrase.root() else {
                    panic!()
                };
                for i in (1..=DEPTH).rev() {
                    let Expression::Let(def, use_site) = expr.kind() else {
                        panic!()
                    };
                    let Expression::Name(name) = use_site.kind() else {
                        panic!()
                    };
                    assert_eq!(def.span.start, (DEPTH - i) * "let x = ".len());
                    assert_eq!(name.member.span, use_site.span());
                    assert_eq!(use_site.span().end, expr.span().end);
                    expr = def.body;
                }
                assert!(matches!(expr.kind(), Expression::Unit));
                drop(phrase);

                // A failed parse can leave a complete subtree without a root.
                let mut partial = Arena::default();
                nested(&mut partial, DEPTH).unwrap();
                drop(partial);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
