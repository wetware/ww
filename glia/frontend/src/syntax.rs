pub type Span = std::ops::Range<usize>;

#[derive(Debug, PartialEq, Eq)]
pub struct Spanned<T> {
    pub span: Span,
    pub value: T,
}

pub type Identifier = Spanned<String>;

#[derive(Debug, PartialEq, Eq)]
pub struct Name {
    pub module: Option<Identifier>,
    pub member: Identifier,
}

/// None denotes the discard binder.
pub type Binder = Spanned<Option<String>>;

#[derive(Debug, PartialEq, Eq)]
pub enum Parameter {
    Bind(Binder),
    Unit(Span),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Definition {
    pub span: Span,
    pub binder: Binder,
    pub parameters: Vec<Parameter>,
    pub pure: Option<Span>,
    pub body: Expr,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Phrase {
    Definition(Definition),
    Expression(Expr),
}

pub type Expr = Spanned<Expression>;

#[derive(Debug, PartialEq, Eq)]
pub enum Expression {
    Name(Name),
    Integer(i32),
    Unit,
    Group(Box<Expr>),
    Pair(Box<Expr>, Box<Expr>),
    Let(Box<Definition>, Box<Expr>),
    Func(Vec<Parameter>, Box<Expr>),
    Perform(Name, Box<Expr>),
    /// Apply one argument at a time in source order.
    Apply(Box<Expr>, Vec<Expr>),
    /// Prefix signs in source order, applied from right to left.
    Negate(Vec<Span>, Box<Expr>),
    /// Left fold at one precedence level. Flat chains avoid recursive
    /// traversal and drop for long sequences of operators.
    Infix(Box<Expr>, Vec<(Spanned<Operator>, Expr)>),
}

#[derive(Debug, PartialEq, Eq)]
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
