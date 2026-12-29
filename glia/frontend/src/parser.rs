use crate::syntax::arena::*;
use crate::{
    lexer, Diagnostic, DiagnosticKind, Failure, File, Identifier, Name, Operation, Operator,
    ParsedPhrase, ShortCircuitOperator, Span, Spanned,
};
use lalrpop_util::{lalrpop_mod, ParseError};

lalrpop_mod!(
    #[allow(clippy::type_complexity)]
    grammar
);
lalrpop_mod!(prelude);

/// Maximum UTF-8 bytes per input, before lexing. See doc/glia/parser.md.
pub const SOURCE_BYTES: usize = 1024 * 1024;
/// Maximum source tokens. Reserve the mode token and two extra LR states
/// in the 2T+2 bound. The synthetic token never consumes the source budget.
pub const TOKEN_BUDGET: usize = (1 << 17) / 2 - 2;

#[derive(Clone, Debug)]
enum Token<'a> {
    File,
    Phrase,
    Identifier(&'a str),
    Constructor(&'a str),
    Module(&'a str),
    Variable(&'a str),
    Integer,
    Text,
    Compare(crate::Comparison),
    Symbol(&'a str),
}

enum Parsed {
    File {
        roots: Vec<DefId>,
        groups: Vec<GroupId>,
    },
    Phrase(Root),
}

type Error<'a> = ParseError<usize, Token<'a>, Failure>;

/// Keep the parser's end-of-input observation separate from rendering.
/// Other failures can also have an empty span and no offending text.
#[derive(Debug)]
pub struct ParseFailure {
    pub diagnostic: Diagnostic,
    pub unexpected_eof: bool,
}

impl ParseFailure {
    fn from_parser(source: &str, phrase: bool, error: Error<'_>) -> Self {
        let brace_eof = matches!(
            &error,
            ParseError::UnrecognizedToken {
                token: (_, Token::Symbol("{"), end),
                ..
            } if source[*end..].trim().is_empty()
        );
        // `match x {}` parses the subject as `x {}` and then lacks arms. That
        // is malformed, not an unfinished phrase. A trailing `{` or `case`
        // remains unfinished through the normal EOF paths.
        let match_closed = matches!(
            &error,
            ParseError::UnrecognizedEof { expected, .. }
                if expected.iter().any(|e| e.trim_matches('"') == "{case")
                    && source.trim_end().ends_with('}')
        );
        Self {
            unexpected_eof: (matches!(
                error,
                ParseError::UnrecognizedEof { .. }
                    | ParseError::User {
                        error: Failure::UnclosedString(_)
                    }
            ) || brace_eof)
                && !match_closed,
            diagnostic: report(source, error, |expected, prefix| {
                source_hint(expected, phrase.then_some(prefix))
            }),
        }
    }
}

/// Parse zero or more definitions. Entry-point checks belong to the checker.
pub fn parse_file(source: &str) -> Result<File, Diagnostic> {
    let (arena, Parsed::File { roots, groups }) =
        parse(source, Token::File, false).map_err(|e| e.diagnostic)?
    else {
        unreachable!()
    };
    // The bootstrap Some atom groups its argument more tightly than
    // ordinary application. A locally declared Some uses ordinary precedence
    // throughout the file, including before its declaration.
    if arena
        .types
        .iter()
        .flat_map(|d| &d.constructors)
        .any(|c| c.name.value == "Some")
        && arena.ambiguous_some()
    {
        drop((arena, roots, groups));
        let (arena, Parsed::File { roots, groups }) =
            parse(source, Token::File, true).map_err(|e| e.diagnostic)?
        else {
            unreachable!()
        };
        return Ok(File {
            arena,
            roots,
            groups,
        });
    }
    Ok(File {
        arena,
        roots,
        groups,
    })
}

/// Parse exactly one definition or expression.
pub fn parse_phrase(source: &str) -> Result<ParsedPhrase, Diagnostic> {
    parse_phrase_with_status(source).map_err(|e| e.diagnostic)
}

/// Parse the same single root as [`parse_phrase`], distinguishing unexpected
/// end of input for interactive continuation.
pub fn parse_phrase_with_status(source: &str) -> Result<ParsedPhrase, ParseFailure> {
    let (arena, Parsed::Phrase(root)) = parse(source, Token::Phrase, false)? else {
        unreachable!()
    };
    let failure = |error| ParseFailure::from_parser(source, true, ParseError::User { error });
    let mut phrase = ParsedPhrase::new(arena, root).map_err(failure)?;
    if phrase.arena().ambiguous_some() {
        phrase
            .ordinary
            .try_reserve_exact(1)
            .map_err(|_| failure(Failure::Allocation(0)))?;
        let (arena, Parsed::Phrase(root)) = parse(source, Token::Phrase, true)? else {
            unreachable!()
        };
        phrase
            .ordinary
            .push(ParsedPhrase::new(arena, root).map_err(failure)?);
    }
    Ok(phrase)
}

fn file(arena: &mut Arena, groups: Vec<GroupId>) -> Result<Parsed, Failure> {
    let total = groups.iter().map(|&g| arena.group_len(g)).sum();
    let at = groups
        .first()
        .map(|&g| arena[arena[g].first].span.start)
        .unwrap_or(0);
    let mut roots = Vec::new();
    roots
        .try_reserve_exact(total)
        .map_err(|_| Failure::Allocation(at))?;
    for &group in &groups {
        roots.extend(arena.group_definitions(group));
    }
    Ok(Parsed::File { roots, groups })
}

fn phrase_group(arena: &Arena, group: GroupId) -> Root {
    if arena.group_len(group) == 1 {
        Root::Definition(arena[group].first)
    } else {
        Root::Group(group)
    }
}

fn local_group(
    arena: &mut Arena,
    start: usize,
    group: GroupId,
    body: ExprId,
) -> Result<ExprId, Failure> {
    let end = arena[body].span.end;
    if arena.group_len(group) == 1 {
        let def = arena[group].first;
        arena.push(start..end, Node::Let(def, body))
    } else {
        arena.push(start..end, Node::LetGroup(group, body))
    }
}

fn parse(
    source: &str,
    mode: Token<'static>,
    shadowed: bool,
) -> Result<(Arena, Parsed), ParseFailure> {
    let mut arena = Arena::default();
    let phrase = matches!(mode, Token::Phrase);
    let tokens = tokens(source, false).map_err(|diagnostic| ParseFailure {
        diagnostic,
        unexpected_eof: false,
    })?;
    let tokens = tokens.map(|token| match token {
        Ok((l, Token::Symbol("Some"), r)) if shadowed => Ok((l, Token::Constructor("Some"), r)),
        other => other,
    });
    let input = std::iter::once(Ok((0, mode, 0))).chain(tokens);
    let parsed = grammar::InputParser::new()
        .parse(source, &mut arena, input)
        .map_err(|error| ParseFailure::from_parser(source, phrase, error))?;
    Ok((arena, parsed))
}

/// Parse the operation declarations selected by the caller.
pub fn parse_prelude(source: &str) -> Result<Vec<Operation>, Diagnostic> {
    prelude::PreludeParser::new()
        .parse(tokens(source, true)?)
        .map_err(|error| report(source, error, |expected, _| prelude_hint(expected)))
}

type Lexeme<'a> = Result<(usize, Token<'a>, usize), Failure>;

fn tokens(source: &str, prelude: bool) -> Result<impl Iterator<Item = Lexeme<'_>>, Diagnostic> {
    if source.len() > SOURCE_BYTES {
        let start = source.floor_char_boundary(SOURCE_BYTES);
        let end = source.ceil_char_boundary(SOURCE_BYTES + 1);
        return Err(Diagnostic::new(
            DiagnosticKind::SourceLimit,
            source,
            start..end,
            "at most 1048576 source bytes",
        ));
    }
    let mut offset = 0;
    let mut member = false;
    let mut adjacent_index = false;
    let mut remaining = TOKEN_BUDGET;
    Ok(std::iter::from_fn(move || {
        let token = lexer::next(source, offset);
        if token.value.is_empty() {
            return None;
        }
        if remaining == 0 {
            offset = source.len();
            return Some(Err(Failure::Tokens(token.span)));
        }
        remaining -= 1;
        // Preserve the reserved postfix reading of f[0]. A separated
        // bracket starts a list argument. Never reinterpret an index.
        if !prelude && adjacent_index && token.value == "[" && offset == token.span.start {
            return Some(Err(Failure::Syntax(
                token.span,
                "a gap before a list argument (indexing is unsupported)",
            )));
        }
        offset = token.span.end;
        // Adjacent f"..." is reserved for interpolation. Never silently
        // change it into an ordinary application of a binding named f.
        if !prelude && token.value == "f" && source[offset..].starts_with('"') {
            return Some(Err(Failure::Syntax(
                token.span.start..offset + 1,
                "a gap before a string argument (interpolation is unsupported)",
            )));
        }
        // Preserve qualified members and the separately parsed prelude.
        let keyword = !prelude && !member && token.branch_keyword();
        member = token.value == "::";
        // A brace immediately followed by `case` opens match arms, never a
        // map literal. Keep the two brace forms distinct for LR parsing.
        let match_brace =
            !prelude && token.value == "{" && lexer::next(source, offset).value == "case";
        let kind = if match_brace {
            Token::Symbol("{case")
        } else if token.decimal() {
            Token::Integer
        } else if !prelude && token.value.starts_with('"') {
            Token::Text
        } else if !prelude && token.value == "'" {
            let var = lexer::next(source, offset);
            if var.span.start != offset || !var.value.starts_with(|c: char| c.is_ascii_lowercase())
            {
                return Some(Err(Failure::Syntax(
                    token.span,
                    "a type variable such as `'a`",
                )));
            }
            offset = var.span.end;
            Token::Variable(&source[token.span.start..offset])
        } else if !prelude
            && token.identifier()
            && (!keyword || matches!(token.value, "Some" | "None"))
        {
            let next = lexer::next(source, offset);
            if next.value == "::" {
                Token::Module(token.value)
            } else if keyword
                && (token.value == "None"
                    // A wildcard can start a pattern, but never an expression atom.
                    || next.value == "_"
                    || (next.starts_atom()
                        && !(next.value == "{"
                            && lexer::next(source, next.span.end).value == "case")))
            {
                // Preserve the bootstrap expression shapes, including
                // application precedence in `f Some x`. Name resolution can
                // still shadow either constructor in an ordinary module.
                Token::Symbol(token.value)
            } else if token.value.starts_with(|c: char| c.is_ascii_uppercase()) {
                Token::Constructor(token.value)
            } else {
                Token::Identifier(token.value)
            }
        } else if !keyword && token.identifier() && !(prelude && token.value == "Option") {
            Token::Identifier(token.value)
        } else {
            use crate::Comparison::*;
            match token.value {
                "==" => Token::Compare(Equal),
                "!=" => Token::Compare(NotEqual),
                "<=" => Token::Compare(LessEqual),
                ">=" => Token::Compare(GreaterEqual),
                _ => Token::Symbol(token.value),
            }
        };
        adjacent_index = matches!(
            kind,
            Token::Identifier(_)
                | Token::Constructor(_)
                | Token::Integer
                | Token::Text
                | Token::Symbol(")" | "]" | "}" | "true" | "false" | "None" | "Some")
        );
        Some(Ok((token.span.start, kind, offset)))
    }))
}

fn append<'a, T>(mut list: Vec<T>, item: T, at: usize) -> Result<Vec<T>, Error<'a>> {
    // A chain of single-parameter lambdas retains one list per lambda.
    // Allocate just the first element, then grow geometrically.
    if list.is_empty() {
        list.try_reserve_exact(1)
    } else {
        list.try_reserve(1)
    }
    .map_err(|_| Failure::Allocation(at))?;
    list.push(item);
    Ok(list)
}

fn identifier<'a>(span: Span, text: &str) -> Result<Identifier, Error<'a>> {
    let mut value = String::new();
    value
        .try_reserve_exact(text.len())
        .map_err(|_| Failure::Allocation(span.start))?;
    value.push_str(text);
    Ok(Identifier { span, value })
}

fn type_node(
    terms: &mut Vec<Spanned<crate::TypeExprKind>>,
    span: Span,
    value: crate::TypeExprKind,
) -> Result<(), Failure> {
    terms
        .try_reserve(1)
        .map_err(|_| Failure::Allocation(span.start))?;
    terms.push(Spanned { span, value });
    Ok(())
}

fn name(first: Identifier, member: Option<Identifier>) -> Name {
    match member {
        Some(member) => Name {
            module: Some(first),
            member,
        },
        None => Name {
            module: None,
            member: first,
        },
    }
}

// A decimal can absorb the innermost minus only if application does not
// bind first. Read the lookahead again without advancing the token stream.
fn decimal<'a>(
    source: &str,
    arena: &mut Arena,
    at: usize,
    mut signs: Vec<Span>,
) -> Result<(Vec<Span>, ExprId), Error<'a>> {
    let digits = lexer::next(source, at);
    let sign = if !signs.is_empty() && !lexer::next(source, digits.span.end).starts_atom() {
        signs.pop()
    } else {
        None
    };
    let span = sign.as_ref().map_or(digits.span.start, |s| s.start)..digits.span.end;
    let value = digits
        .value
        .parse::<i64>()
        .ok()
        .map(|n| if sign.is_some() { -n } else { n })
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| Failure::Literal(span.clone()))?;
    Ok((signs, arena.push(span, Node::Integer(value))?))
}

// Reserve the remainder after the opening quote. All accepted escapes
// shrink, and unescaped scalar values retain their original UTF-8 bytes.
fn decoded_string(source: &str, span: Span) -> Result<String, Failure> {
    let mut value = String::new();
    value
        .try_reserve_exact(span.len() - 1)
        .map_err(|_| Failure::Allocation(span.start))?;
    let mut chars = source[span.clone()].char_indices().skip(1);
    while let Some((i, ch)) = chars.next() {
        let start = span.start + i;
        value.push(match ch {
            '"' => return Ok(value),
            '\\' => match chars.next() {
                Some((_, 'n')) => '\n',
                Some((_, 'r')) => '\r',
                Some((_, 't')) => '\t',
                Some((_, c @ ('"' | '\\'))) => c,
                Some((_, c)) => {
                    return Err(Failure::Syntax(
                        start..start + 1 + c.len_utf8(),
                        r#"a string escape (\\, \", \n, \r or \t)"#,
                    ))
                }
                None => return Err(Failure::UnclosedString(span.end)),
            },
            '\n' | '\r' => return Err(Failure::Syntax(start..start + 1, "an escaped line break")),
            c => c,
        });
    }
    Err(Failure::UnclosedString(span.end))
}

fn string_literal(source: &str, span: Span, arena: &mut Arena) -> Result<ExprId, Failure> {
    let value = decoded_string(source, span.clone())?;
    arena.push(span, Node::String(value))
}

fn map_entry(source: &str, key: Span, value: ExprId) -> Result<MapField, Failure> {
    let text = decoded_string(source, key.clone())?;
    Ok(MapField { key, text, value })
}

fn upper_definition(
    arena: &mut Arena,
    start: usize,
    id: Identifier,
    (parameters, pure): (Vec<crate::Parameter>, Option<Span>),
    body: ExprId,
) -> Result<DefId, Failure> {
    arena.define(Def {
        public: false,
        recursive: false,
        span: start..arena[body].span.end,
        binder: crate::Binder {
            span: id.span,
            value: Some(id.value),
        },
        parameters,
        pure,
        body,
    })
}

// A sequence of uppercase parameters can also be nested constructors.
// Build the pattern inside out without recursing on source depth.
fn upper_pattern<'a>(
    arena: &mut Arena,
    id: &Identifier,
    params: &[crate::Parameter],
    mut payload: Option<PatId>,
    end: usize,
) -> Result<Option<PatId>, Error<'a>> {
    let upper = |s: &str| s.starts_with(|c: char| c.is_ascii_uppercase());
    // Check the whole prefix before allocating nodes for an alternative.
    for (i, param) in params.iter().enumerate() {
        let crate::Parameter::Bind(b) = param else {
            return Ok(None);
        };
        if (payload.is_some() || i + 1 < params.len()) && !b.value.as_deref().is_some_and(upper) {
            return Ok(None);
        }
    }
    for param in params.iter().rev() {
        let crate::Parameter::Bind(b) = param else {
            unreachable!()
        };
        let value = b
            .value
            .as_ref()
            .map(|n| identifier(b.span.clone(), n))
            .transpose()?;
        payload = Some(match value {
            Some(part) if upper(&part.value) => {
                let name = arena.name(name(part, None))?;
                arena.constructor_pattern(b.span.start..end, name, payload)?
            }
            _ => arena.pattern(
                b.span.clone(),
                Pat::Bind(crate::Binder {
                    span: b.span.clone(),
                    value: value.map(|v| v.value),
                }),
            )?,
        });
    }
    let name = arena.name(name(identifier(id.span.clone(), &id.value)?, None))?;
    Ok(Some(arena.pattern(
        id.span.start..end,
        Pat::Constructor(name, payload),
    )?))
}

// Keep the ordinary definition available when no constructor is in scope.
// The two readings share both expressions and the same source spans.
fn upper_local<'a>(
    arena: &mut Arena,
    start: usize,
    id: Identifier,
    params: (Vec<crate::Parameter>, Option<Span>),
    rhs: ExprId,
    body: ExprId,
) -> Result<ExprId, Error<'a>> {
    let span = start..arena[body].span.end;
    let pattern = if params.1.is_none() {
        let end = match params.0.last() {
            Some(crate::Parameter::Bind(b)) => b.span.end,
            _ => id.span.end,
        };
        upper_pattern(arena, &id, &params.0, None, end)?
    } else {
        None
    };
    let def = upper_definition(arena, start, id, params, rhs)?;
    let node = match pattern {
        Some(p) => Node::UpperLet(def, p, body),
        None => Node::Let(def, body),
    };
    Ok(arena.push(span, node)?)
}

fn unary(
    arena: &mut Arena,
    (signs, head): (Vec<Span>, ExprId),
    args: Vec<ExprId>,
) -> Result<ExprId, Failure> {
    let call = match args.last() {
        None => head,
        Some(&last) => arena.push(
            arena[head].span.start..arena[last].span.end,
            Node::Apply(head, args),
        )?,
    };
    match signs.first() {
        None => Ok(call),
        Some(first) => arena.push(first.start..arena[call].span.end, Node::Negate(signs, call)),
    }
}

fn infix(
    arena: &mut Arena,
    first: ExprId,
    rest: Vec<(Spanned<Operator>, ExprId)>,
) -> Result<ExprId, Failure> {
    match rest.last() {
        None => Ok(first),
        Some((_, last)) => arena.push(
            arena[first].span.start..arena[*last].span.end,
            Node::Infix(first, rest),
        ),
    }
}

fn pipeline(
    arena: &mut Arena,
    first: ExprId,
    rest: Vec<(Span, ExprId)>,
) -> Result<ExprId, Failure> {
    match rest.last() {
        None => Ok(first),
        Some((_, last)) => arena.push(
            arena[first].span.start..arena[*last].span.end,
            Node::Pipe(first, rest),
        ),
    }
}

fn short_circuit(
    arena: &mut Arena,
    first: ExprId,
    rest: Vec<(Spanned<ShortCircuitOperator>, ExprId)>,
) -> Result<ExprId, Failure> {
    let mut expr = first;
    for (op, right) in rest {
        let span = arena[expr].span.start..arena[right].span.end;
        expr = arena.push(span, Node::ShortCircuit(expr, op.value, op.span, right))?;
    }
    Ok(expr)
}

fn report(
    source: &str,
    error: Error<'_>,
    hint: impl FnOnce(&[String], &str) -> &'static str,
) -> Diagnostic {
    use DiagnosticKind::*;
    let (kind, span, expected) = match error {
        ParseError::User { error } => match error {
            Failure::Allocation(at) => (AllocationFailure, at..at, "memory for syntax storage"),
            Failure::Literal(span) => (
                LiteralOutOfRange,
                span,
                "an i32 literal in -2147483648..=2147483647",
            ),
            Failure::Syntax(span, expected) => (Syntax, span, expected),
            Failure::UnclosedString(at) => (Syntax, at..at, "a closing double quote"),
            Failure::Tokens(span) => (TokenLimit, span, "at most 65534 source tokens"),
        },
        ParseError::UnrecognizedToken {
            token: (l, _, r),
            expected,
        } => (Syntax, l..r, hint(&expected, &source[..l])),
        ParseError::UnrecognizedEof { expected, .. } => {
            (Syntax, source.len()..source.len(), hint(&expected, source))
        }
        ParseError::ExtraToken { token: (l, _, r) } => (Syntax, l..r, "end of input"),
        ParseError::InvalidToken { location } => (Syntax, location..location, "a valid token"),
    };
    Diagnostic::new(kind, source, span, expected)
}

// LALRPOP lists viable terminals but omits EOF. When `in` is viable,
// only the opening `let` of a phrase can also end as a definition.
// Scan the accepted prefix on this error path only, without building syntax.
fn at_outer_definition(prefix: &str) -> bool {
    let first = lexer::next(prefix, 0);
    if first.value != "let" || lexer::next(prefix, first.span.end).value == "(" {
        return false;
    }
    let mut offset = first.span.end;
    let mut pending = 1;
    loop {
        let token = lexer::next(prefix, offset);
        match token.value {
            "" => return pending == 1,
            "let" => pending += 1,
            "in" if pending == 1 => return false,
            "in" => pending -= 1,
            _ => {}
        }
        offset = token.span.end;
    }
}

// Translate the viable terminals as a set. No generated names or raw
// terminal lists escape through Diagnostic.
fn source_hint(expected: &[String], phrase_prefix: Option<&str>) -> &'static str {
    let has = |s: &str| expected.iter().any(|e| e.trim_matches('"') == s);
    if has("]") {
        return if has(",") {
            "another list item or `]`"
        } else if has("identifier") {
            "a list item or `]`"
        } else {
            "`]` to close the list"
        };
    }
    if has("{case") {
        return "`{` before the match cases";
    }
    if has("case") {
        return if has("}") {
            "another `case` or `}`"
        } else {
            "a match case"
        };
    }
    if has("None") && has("_") && !has("let") {
        return "an identifier or a pattern";
    }
    if has("then") {
        return "`then` after the condition";
    }
    if has("else") {
        return "`else` after the true branch";
    }
    if has("in") {
        if !has("*") {
            return "`in` after the local definition";
        }
        return if phrase_prefix.is_some_and(at_outer_definition) {
            "an expression continuation, `in` after a local definition or end of phrase"
        } else {
            "an expression continuation or `in` after the local definition"
        };
    }
    if has("=") {
        return if has("!pure") {
            "another parameter, `!pure` or `=`"
        } else if has("_") {
            "a parameter or `=`"
        } else {
            "`=` before the definition body"
        };
    }
    if has("->") {
        return if has("(") {
            "`->` after function parameters"
        } else {
            "`->` after the pattern"
        };
    }
    if has("_") {
        return if has("(") {
            "an identifier, `_` or a parenthesized parameter or pattern"
        } else {
            "an identifier or `_`"
        };
    }
    if has(")") {
        return if has("func") {
            "an expression or `)`"
        } else {
            "`)` to close the expression or parameter"
        };
    }
    if has("variable") {
        return "a type expression or type variable";
    }
    if has("constructor") && !has("identifier") {
        return "a capitalized constructor";
    }
    if has("let") && !has("func") {
        return "`let` to start a definition";
    }
    if has("*") {
        return "an expression continuation or end of phrase";
    }
    if has("integer") {
        return "an operand (name, integer, bool, string or parenthesized expression)";
    }
    if has("identifier") {
        return "an identifier";
    }
    "end of phrase"
}

fn prelude_hint(expected: &[String]) -> &'static str {
    let has = |s: &str| expected.iter().any(|e| e.trim_matches('"') == s);
    if has("operation") {
        return "`operation` to start a declaration";
    }
    if has(":") {
        return "`:` after the operation name";
    }
    if has("->") {
        return "`->` before the result type";
    }
    if has("!") {
        return "`!` before the effect row";
    }
    if has("{") {
        return "`{` to start the effect row";
    }
    if has("}") {
        return if has(",") {
            "`,` or `}` after the effect"
        } else {
            "an effect or `}` to close the effect row"
        };
    }
    if has(")") {
        return "`)` after the effect argument";
    }
    if has("Option") {
        return "an identifier";
    }
    "a type argument after `Option`"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_error_spans_do_not_identify_eof() {
        for error in [
            ParseError::InvalidToken { location: 1 },
            ParseError::User {
                error: Failure::Allocation(1),
            },
        ] {
            let failure = ParseFailure::from_parser("x", true, error);
            assert_eq!(failure.diagnostic.span, 1..1);
            assert_eq!(failure.diagnostic.found, None);
            assert!(!failure.unexpected_eof);
        }
    }

    #[test]
    fn interactive_status_preserves_the_phrase_diagnostic() {
        for (src, eof) in [
            ("let x = ", true),
            ("(1 + 2", true),
            ("x +\n  ", true),
            ("1 ) +", false),
            ("1 ⚗", false),
            ("2147483648", false),
            (&" ".repeat(SOURCE_BYTES + 1), false),
            (&"-".repeat(TOKEN_BUDGET + 1), false),
        ] {
            let failure = parse_phrase_with_status(src).unwrap_err();
            assert_eq!(failure.unexpected_eof, eof);
            assert_eq!(failure.diagnostic, parse_phrase(src).unwrap_err());
        }
    }
}
