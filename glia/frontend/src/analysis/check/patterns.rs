//! Type patterns against one checked value. No projection calls, synthetic
//! initializers or additional evaluation effects are introduced.
use super::*;
use crate::{Pattern, PatternKind as P};

impl<'f> Checker<'_, 'f, '_> {
    // All field schemes have the same exterior. Open one single-use mark
    // per named field before checking the RHS, then close in LIFO order.
    pub(super) fn pattern_marks(&mut self, root: Pattern<'f>) -> Result<Vec<Declaration>> {
        let mut first = root;
        loop {
            self.tx.charge(1)?;
            first = match first.kind() {
                P::Pair(x, _) | P::Cons(x, _) | P::Some(x) | P::Constructor(_, Some(x)) => x,
                P::Tuple(fields) => fields.get(0).ok_or(Error::InvalidHandle)?,
                _ => break,
            };
        }
        let mut marks = Vec::new();
        for p in root.postorder_from(first) {
            self.tx.charge(1)?;
            if matches!(p.kind(),P::Bind(b) if b.value.is_some()) {
                push(&mut marks, self.tx.declaration()?)?;
            }
        }
        Ok(marks)
    }

    pub(super) fn bind_pattern(
        &mut self,
        root: Pattern<'f>,
        value: Fact,
        mut marks: Option<Vec<Declaration>>,
        numbers: Option<usize>,
    ) -> Result<Scope> {
        let mut pending = Vec::new();
        let mut names: Vec<(&crate::Binder, usize)> = Vec::new();
        push(&mut pending, (root, value.judgment.ty))?;
        while let Some((p, ty)) = pending.pop() {
            self.tx.charge(1)?;
            *self.span = p.span();
            let mut constructor = None;
            let mut alternatives = 2;
            let named = match p.kind() {
                P::Constructor(n, child) => Some((
                    n.module.as_ref().map(|m| m.value.as_str()),
                    n.member.value.as_str(),
                    child,
                )),
                P::Some(child) => Some((None, "Some", Some(child))),
                P::None => Some((None, "None", None)),
                _ => None,
            };
            if let Some((module, name, child)) = named {
                if let Some(ResolvedConstructor {
                    id,
                    ty: result,
                    payload,
                    alternatives: count,
                }) = self.constructor(module, name)?
                {
                    alternatives = count;
                    self.tx.unify(result, ty, self.origin(p.span()))?;
                    match (child, payload) {
                        (Some(c), Some(t)) => push(&mut pending, (c, t))?,
                        (None, None) => (),
                        _ => return Err(Problem::Unsupported),
                    }
                    constructor = Some(id);
                }
            }
            match p.kind() {
                _ if constructor.is_some() => (),
                P::Constructor(..) => return Err(Problem::Unresolved),
                P::Tuple(fields) => {
                    alternatives = 1;
                    let mut types = Vec::new();
                    for _ in fields.iter() {
                        push(&mut types, self.tx.alloc(Shape::Variable)?)?;
                    }
                    let tuple = self.tx.alloc_tuple(&types)?;
                    self.tx.unify(tuple, ty, self.origin(p.span()))?;
                    for item in fields.iter().zip(types).rev() {
                        push(&mut pending, item)?;
                    }
                }
                P::Bind(b) => {
                    if let Some(name) = &b.value {
                        // An unknown constructor cannot act as a catch-all.
                        if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                            return Err(Problem::Unresolved);
                        }
                        for (earlier, _) in &names {
                            let other = earlier.value.as_ref().unwrap();
                            self.tx.charge(1)?;
                            if other.len() == name.len() {
                                self.tx.charge(name.len())?;
                                if name == other {
                                    return Err(Problem::DuplicateBinder);
                                }
                            }
                        }
                        push(&mut names, (b, p.index()))?;
                    }
                }
                P::Cons(_, _) | P::EmptyList => {
                    let element = match self.tx.pattern_shape(ty)? {
                        Shape::List(t) => t,
                        _ => {
                            let t = self.tx.alloc(Shape::Variable)?;
                            let list = self.tx.alloc(Shape::List(t))?;
                            self.tx.unify(list, ty, self.origin(p.span()))?;
                            t
                        }
                    };
                    if let P::Cons(head, tail) = p.kind() {
                        // The remaining suffix has the subject's exact type.
                        push(&mut pending, (tail, ty))?;
                        push(&mut pending, (head, element))?;
                    }
                }
                P::Pair(x, y) => {
                    alternatives = 1;
                    let (left, right) = match self.tx.pattern_shape(ty)? {
                        Shape::Pair(l, r) => (l, r),
                        _ => {
                            let l = self.tx.alloc(Shape::Variable)?;
                            let r = self.tx.alloc(Shape::Variable)?;
                            let pair = self.tx.alloc(Shape::Pair(l, r))?;
                            self.tx.unify(pair, ty, self.origin(p.span()))?;
                            (l, r)
                        }
                    };
                    push(&mut pending, (y, right))?;
                    push(&mut pending, (x, left))?;
                }
                P::Some(_) | P::None => {
                    let arg = match self.tx.pattern_shape(ty)? {
                        Shape::Option(t) => t,
                        _ => {
                            let t = self.tx.alloc(Shape::Variable)?;
                            let option = self.tx.alloc(Shape::Option(t))?;
                            self.tx.unify(option, ty, self.origin(p.span()))?;
                            t
                        }
                    };
                    if let P::Some(x) = p.kind() {
                        push(&mut pending, (x, arg))?;
                    }
                }
                P::Bool(_) => {
                    let boolean = self.tx.alloc(Shape::Bool)?;
                    self.tx.unify(boolean, ty, self.origin(p.span()))?;
                }
            }
            self.tables.patterns[p.index()] = Some(super::super::PatternFact {
                ty,
                constructor,
                alternatives,
                binding: None,
                arm_effect: None,
            });
        }
        self.equality()?;
        if marks.is_some() {
            *self.span = root.span();
            exhaustive(self.tx, &self.tables, [root]).map_err(|e| match e {
                Problem::NonExhaustive => Problem::RefutablePattern,
                other => other,
            })?;
        }
        if let Some(start) = numbers {
            self.finish_numbers(start)?;
        }
        // Finish matching before freezing anything. A later component
        // can refine a variable shared with an earlier one.
        let mut scope = value.scope;
        for (binder, index) in names {
            let start = self.allocated();
            let ty = self.tables.patterns[index].unwrap().ty;
            let (mark, kind) = match &mut marks {
                Some(ms) => (
                    ms.pop().ok_or(Error::InvalidHandle)?,
                    if value.nonexpansive() {
                        Initializer::NonexpansivePattern
                    } else {
                        Initializer::Other
                    },
                ),
                // A case binds part of one scrutinee instance, never a new scheme.
                None => (self.tx.declaration()?, Initializer::Other),
            };
            let id = self.tx.freeze(
                mark,
                kind,
                Judgment {
                    ty,
                    evaluation: self.empty,
                },
                self.origin(binder.span.clone()),
            )?;
            self.record(id, binder, scope, BindingKind::Value, false, start)?;
            self.tables.patterns[index].as_mut().unwrap().binding = Some(id);
            scope = Some(id);
        }
        Ok(scope)
    }

    pub(super) fn match_arm(
        &mut self,
        expr: Expr<'f>,
        index: usize,
        prefix: Option<JoinOperand>,
    ) -> Result<Option<Fact>> {
        let Expression::Match(value, arms) = expr.kind() else {
            unreachable!()
        };
        let subject = self.fact(value);
        let mut effect = subject.effect;
        if let Some(prefix) = prefix {
            let first = self.fact(arms.get(0).unwrap().1);
            let (root, body) = arms.get(index - 1).unwrap();
            let arm = if index == 1 {
                first
            } else {
                self.operand(body, first.judgment.ty)?
            };
            *self.span = expr.span();
            let last = index == arms.iter().len();
            let end = if last {
                expr.span().end
            } else {
                body.span().end
            };
            effect = self.join(prefix, arm.effect, self.origin(expr.span().start..end))?;
            self.tables.patterns[root.index()]
                .as_mut()
                .unwrap()
                .arm_effect = Some(effect);
            if last {
                exhaustive(self.tx, &self.tables, arms.iter().map(|(p, _)| p))?;
                return Ok(Some(Fact::new(subject.scope, first.judgment.ty, effect)));
            }
        }
        let (pattern, body) = arms.get(index).unwrap();
        let scope = self.bind_pattern(pattern, subject, None, None)?;
        push(&mut self.tasks, Task::Match(expr, index + 1, Some(effect)))?;
        push(&mut self.tasks, Task::Eval(body, scope, Position::Ordinary))?;
        Ok(None)
    }
}

// Rows are conjunctions of remaining pattern tests, with the next column
// at the end. None denotes a wildcard, including an ordinary binder.
type RowTests<'a> = Vec<Option<Pattern<'a>>>;
fn test(p: Pattern<'_>) -> Option<Pattern<'_>> {
    (!matches!(p.kind(), P::Bind(_))).then_some(p)
}

// Each matrix must cover its entire remaining domain. Only split on an
// observed constructor. This also handles correlated tests across fields.
// Use an explicit stack and charge even unsuccessful splits and row copies.
fn exhaustive<'a>(
    tx: &mut Transaction<'_>,
    tables: &Tables,
    arms: impl IntoIterator<Item = Pattern<'a>>,
) -> Result<()> {
    let mut pending = Vec::new();
    let mut initial: Vec<RowTests<'_>> = Vec::new();
    for p in arms {
        tx.charge(1)?;
        let mut row = Vec::new();
        push(&mut row, test(p))?;
        push(&mut initial, row)?;
    }
    push(&mut pending, initial)?;
    while let Some(mut rows) = pending.pop() {
        if rows.is_empty() {
            return Err(Problem::NonExhaustive);
        }
        // A row of binders covers the rest of this domain, even if
        // subsequent arms inspect many independent fields.
        let mut covered = false;
        for row in &rows {
            let mut any = false;
            for cell in row.iter().rev() {
                tx.charge(1)?;
                if cell.is_some() {
                    any = true;
                    break;
                }
            }
            if !any {
                covered = true;
                break;
            }
        }
        if covered {
            continue;
        }
        tx.charge(rows.len())?;
        let head = rows.iter().find_map(|r| r.last().copied().flatten());
        let Some(head) = head else {
            for r in &mut rows {
                r.pop();
            }
            push(&mut pending, rows)?;
            continue;
        };
        // Type checking guarantees every constructor in a column belongs
        // to the same family. Products have just one constructor.
        let alternatives = tables.patterns[head.index()]
            .ok_or(Error::InvalidHandle)?
            .alternatives;
        let tag = |p: Pattern<'_>| -> Result<usize> {
            let fact = tables.patterns[p.index()].ok_or(Error::InvalidHandle)?;
            Ok(match fact.constructor {
                Some(id) => id.ordinal() as usize,
                None => usize::from(matches!(p.kind(), P::Some(_) | P::Cons(..) | P::Bool(true))),
            })
        };
        for variant in 0..alternatives {
            tx.charge(1 + rows.len())?;
            let mut split = Vec::new();
            // An unobserved alternative needs only the wildcard rows.
            let mut width = 0;
            for row in &rows {
                if let Some(p) = row.last().copied().flatten() {
                    if tag(p)? == variant {
                        width = match p.kind() {
                            P::Tuple(items) => items.iter().len(),
                            P::Pair(..) | P::Cons(..) => 2,
                            P::Some(_) | P::Constructor(_, Some(_)) => 1,
                            _ => 0,
                        };
                        break;
                    }
                }
            }
            for row in &rows {
                tx.charge(1)?;
                let (cell, rest) = row.split_last().ok_or(Error::InvalidHandle)?;
                if let Some(p) = cell {
                    if tag(*p)? != variant {
                        continue;
                    }
                }
                tx.charge(rest.len() + width)?;
                let mut next = Vec::new();
                next.try_reserve_exact(rest.len() + width)
                    .map_err(|_| Error::Allocation)?;
                next.extend_from_slice(rest);
                match cell.map(Pattern::kind) {
                    None => next.resize(rest.len() + width, None),
                    Some(P::Pair(a, b) | P::Cons(a, b)) => next.extend([test(b), test(a)]),
                    Some(P::Tuple(items)) => next.extend(items.iter().rev().map(test)),
                    Some(P::Some(x) | P::Constructor(_, Some(x))) => next.push(test(x)),
                    _ => (),
                }
                push(&mut split, next)?;
            }
            if split.is_empty() {
                return Err(Problem::NonExhaustive);
            }
            push(&mut pending, split)?;
        }
    }
    Ok(())
}
