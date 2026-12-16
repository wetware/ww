use crate::lexer::{self, Token};
use crate::syntax::arena::*;
use crate::syntax::*;
use crate::{Diagnostic, DiagnosticKind};

type Result<T> = std::result::Result<T, Diagnostic>;

/// Parse zero or more definitions. Entry-point checks belong to the checker.
pub fn parse_file(source: &str) -> Result<File> {
    let mut parser = Parser::new(source);
    let mut definitions = Vec::new();
    while !parser.at("") {
        definitions.push(parser.definition()?);
    }
    Ok(File {
        arena: parser.arena,
        roots: definitions,
    })
}

/// Parse exactly one definition or expression.
pub fn parse_phrase(source: &str) -> Result<ParsedPhrase> {
    let mut parser = Parser::new(source);
    let phrase = if parser.at("let") {
        // A definition and a local binding share a prefix through the RHS.
        let definition = parser.definition()?;
        if parser.at("in") {
            Root::Expression(parser.local(definition)?)
        } else {
            Root::Definition(definition)
        }
    } else {
        Root::Expression(parser.expr()?)
    };
    parser.expect("", "end of phrase")?;
    Ok(ParsedPhrase {
        arena: parser.arena,
        root: phrase,
    })
}

/// Parse the operation declarations selected by the caller.
pub fn parse_prelude(source: &str) -> Result<Vec<Operation>> {
    let mut parser = Parser::new(source);
    let mut operations = Vec::new();
    while !parser.at("") {
        operations.push(parser.operation()?);
    }
    Ok(operations)
}

struct Parser<'a> {
    source: &'a str,
    token: Token<'a>,
    end: usize,
    depth: usize,
    arena: Arena,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            token: lexer::next(source, 0),
            end: 0,
            depth: 0,
            arena: Arena::default(),
        }
    }

    fn at(&self, text: &str) -> bool {
        self.token.value == text
    }

    fn bump(&mut self) -> Token<'a> {
        self.end = self.token.span.end;
        std::mem::replace(&mut self.token, lexer::next(self.source, self.end))
    }

    fn take(&mut self, text: &str) -> Option<Span> {
        self.at(text).then(|| self.bump().span)
    }

    fn error(&self, expected: &'static str) -> Diagnostic {
        Diagnostic::new(
            DiagnosticKind::Syntax,
            self.source,
            self.token.span.clone(),
            expected,
        )
    }

    fn expect(&mut self, text: &str, expected: &'static str) -> Result<Span> {
        self.take(text).ok_or_else(|| self.error(expected))
    }

    fn identifier(&mut self) -> Result<Identifier> {
        if !self.token.identifier() {
            return Err(self.error("an identifier"));
        }
        let token = self.bump();
        Ok(Identifier {
            span: token.span,
            value: token.value.into(),
        })
    }

    fn name(&mut self) -> Result<Name> {
        let first = self.identifier()?;
        if self.take("::").is_some() {
            Ok(Name {
                module: Some(first),
                member: self.identifier()?,
            })
        } else {
            Ok(Name {
                module: None,
                member: first,
            })
        }
    }

    fn binder(&mut self) -> Result<Binder> {
        if let Some(span) = self.take("_") {
            return Ok(Binder { span, value: None });
        }
        let id = self.identifier()?;
        Ok(Binder {
            span: id.span,
            value: Some(id.value),
        })
    }

    fn parameters(&mut self) -> Result<Vec<Parameter>> {
        let mut params = Vec::new();
        loop {
            if let Some(open) = self.take("(") {
                let close = self.expect(")", "`)` to complete a unit parameter")?;
                params.push(Parameter::Unit(open.start..close.end));
            } else if self.token.identifier() || self.at("_") {
                params.push(Parameter::Bind(self.binder()?));
            } else {
                return Ok(params);
            }
        }
    }

    fn definition(&mut self) -> Result<DefId> {
        let start = self.expect("let", "`let` to start a definition")?.start;
        let binder = self.binder()?;
        let parameters = self.parameters()?;
        if self.at("!pure") && parameters.is_empty() {
            return Err(self.error("a parameter before `!pure`"));
        }
        let pure = self.take("!pure");
        self.expect("=", "`=` before the definition body")?;
        let body = self.expr()?;
        Ok(self.arena.define(Def {
            span: start..self.end,
            binder,
            parameters,
            pure,
            body,
        }))
    }

    fn local(&mut self, definition: DefId) -> Result<ExprId> {
        self.expect("in", "`in` after the local definition")?;
        let start = self.arena[definition].span.start;
        let body = self.expr()?;
        Ok(self
            .arena
            .push(start..self.end, Node::Let(definition, body)))
    }

    fn expr(&mut self) -> Result<ExprId> {
        // Bound recursive descent independently of file length or chain length.
        if self.depth >= 64 {
            return Err(Diagnostic::new(
                DiagnosticKind::NestingLimit,
                self.source,
                self.token.span.clone(),
                "at most 64 nested expressions",
            ));
        }
        self.depth += 1;
        let expr = match self.token.value {
            "let" => {
                let definition = self.definition()?;
                self.local(definition)?
            }
            "func" => {
                let start = self.bump().span.start;
                let params = self.parameters()?;
                if params.is_empty() {
                    return Err(self.error("a function parameter"));
                }
                self.expect("->", "`->` after function parameters")?;
                let body = self.expr()?;
                self.arena.push(start..self.end, Node::Func(params, body))
            }
            _ => self.sum()?,
        };
        self.depth -= 1;
        Ok(expr)
    }

    fn sum(&mut self) -> Result<ExprId> {
        let first = self.product()?;
        let mut rest = Vec::new();
        while self.at("+") || self.at("-") {
            let value = if self.at("+") {
                Operator::Add
            } else {
                Operator::Subtract
            };
            rest.push((
                Spanned {
                    span: self.bump().span,
                    value,
                },
                self.product()?,
            ));
        }
        Ok(self.infix(first, rest))
    }

    fn product(&mut self) -> Result<ExprId> {
        let first = self.unary()?;
        let mut rest = Vec::new();
        while let Some(span) = self.take("*") {
            rest.push((
                Spanned {
                    span,
                    value: Operator::Multiply,
                },
                self.unary()?,
            ));
        }
        Ok(self.infix(first, rest))
    }

    fn infix(&mut self, first: ExprId, rest: Vec<(Spanned<Operator>, ExprId)>) -> ExprId {
        if rest.is_empty() {
            return first;
        }
        let start = self.arena[first].span.start;
        self.arena.push(start..self.end, Node::Infix(first, rest))
    }

    fn unary(&mut self) -> Result<ExprId> {
        let mut signs = Vec::new();
        while let Some(span) = self.take("-") {
            signs.push(span);
        }
        // Application binds tighter than unary minus. Only a bare decimal
        // can use the innermost sign to represent i32::MIN.
        let expr = if !signs.is_empty()
            && self.token.decimal()
            && !lexer::next(self.source, self.token.span.end).starts_atom()
        {
            self.integer(signs.pop())?
        } else {
            self.apply()?
        };
        match signs.first() {
            None => Ok(expr),
            Some(sign) => Ok(self
                .arena
                .push(sign.start..self.end, Node::Negate(signs, expr))),
        }
    }

    fn apply(&mut self) -> Result<ExprId> {
        let callee = if let Some(keyword) = self.take("perform") {
            let name = self.name()?;
            let name = self.arena.name(name);
            let arg = self.atom()?;
            self.arena
                .push(keyword.start..self.end, Node::Perform(name, arg))
        } else {
            self.atom()?
        };
        if !self.token.starts_atom() {
            return Ok(callee);
        }
        let mut args = Vec::new();
        while self.token.starts_atom() {
            args.push(self.atom()?);
        }
        Ok(self.arena.push(
            self.arena[callee].span.start..self.end,
            Node::Apply(callee, args),
        ))
    }

    fn integer(&mut self, sign: Option<Span>) -> Result<ExprId> {
        let digits = self.bump();
        let start = sign.as_ref().map_or(digits.span.start, |s| s.start);
        let span = start..self.end;
        let value = digits
            .value
            .parse::<i64>()
            .ok()
            .map(|n| if sign.is_some() { -n } else { n })
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticKind::LiteralOutOfRange,
                    self.source,
                    span.clone(),
                    "an i32 literal in -2147483648..=2147483647",
                )
            })?;
        Ok(self.arena.push(span, Node::Integer(value)))
    }

    fn atom(&mut self) -> Result<ExprId> {
        let start = self.token.span.start;
        let value = if self.token.identifier() {
            let name = self.name()?;
            Node::Name(self.arena.name(name))
        } else if self.token.decimal() {
            return self.integer(None);
        } else if self.take("(").is_some() {
            if self.take(")").is_some() {
                Node::Unit
            } else {
                let first = self.expr()?;
                let value = if self.take(",").is_some() {
                    Node::Pair(first, self.expr()?)
                } else {
                    Node::Group(first)
                };
                self.expect(")", "`)` to close the expression")?;
                value
            }
        } else {
            return Err(self.error("an operand (name, integer or parenthesized expression)"));
        };
        Ok(self.arena.push(start..self.end, value))
    }

    fn operation(&mut self) -> Result<Operation> {
        let start = self
            .expect("operation", "`operation` to start a declaration")?
            .start;
        let name = self.name()?;
        self.expect(":", "`:` after the operation name")?;
        let input = self.ty()?;
        self.expect("->", "`->` before the result type")?;
        let output = self.ty()?;
        let bang = self.expect("!", "`!` before the effect row")?;
        self.expect("{", "`{` to start the effect row")?;
        let mut effects = Vec::new();
        if !self.at("}") {
            loop {
                let name = self.identifier()?;
                let argument = if self.take("(").is_some() {
                    let arg = self.identifier()?;
                    self.expect(")", "`)` after the effect argument")?;
                    Some(arg)
                } else {
                    None
                };
                effects.push(Effect {
                    span: name.span.start..self.end,
                    name,
                    argument,
                });
                if self.take(",").is_none() {
                    break;
                }
            }
        }
        self.expect("}", "`}` to close the effect row")?;
        Ok(Operation {
            span: start..self.end,
            name,
            input,
            output,
            effects: Spanned {
                span: bang.start..self.end,
                value: effects,
            },
        })
    }

    fn ty(&mut self) -> Result<Type> {
        let option = self.take("Option");
        if option.is_some() && (!self.token.identifier() || self.at("Option")) {
            return Err(self.error("a type argument after `Option`"));
        }
        Ok(Type {
            option,
            name: self.identifier()?,
        })
    }
}
